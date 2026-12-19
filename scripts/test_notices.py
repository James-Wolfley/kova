"""Run with python3 scripts/test_notices.py."""

import argparse
import hashlib
import io
from pathlib import Path, PurePosixPath
import runpy
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import notices

COMBINE = runpy.run_path(str(notices.HERE / "combine-notices.py"))


class NoticesTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.package = dict(name="demo", version="1", license="MPL-2.0", license_file=None,
                            manifest_path=str(self.root / "src/index/demo-1/Cargo.toml"),
                            source=notices.INDEX["REGISTRY"])
        Path(self.package["manifest_path"]).parent.mkdir(parents=True)
        self.archive = self.root / "cache/index/demo-1.crate"
        self.archive.parent.mkdir(parents=True)

    def archive_files(self, files):
        with tarfile.open(self.archive, "w:gz") as tar:
            for name, text in files.items():
                member = tarfile.TarInfo("demo-1/" + name)
                member.size = len(text)
                tar.addfile(member, io.BytesIO(text))
        return hashlib.sha256(self.archive.read_bytes()).hexdigest()

    def test_locked_texts_and_source(self):
        license_text = b"Mozilla Public License\r\n" * 30
        digest = self.archive_files({"LICENSE": license_text, "NOTICE": b"credit",
                                     "fonts/OFL.txt": b"font", "vendor/NOTICE.md": b"credit",
                                     "src/license.rs": b"ignored"})
        lock = {"package": [dict(self.package, checksum=digest)]}
        rows = notices.collect([self.package], lock)
        output, missing = notices.render("linux", rows)
        self.assertFalse(missing)
        self.assertIn(license_text, output)
        self.assertIn(b"https://crates.io/api/v1/crates/demo/1/download", output)
        self.assertIn(b"MPL covered source", output)
        self.assertIn(b"vendor/NOTICE.md", output)
        self.assertIn(b"fonts/OFL.txt", output)
        self.assertEqual(output.splitlines().count(b"credit"), 1)
        self.assertNotIn(b"ignored", output)
        self.assertNotIn(str(self.root).encode(), output)

    def test_credits_by_build(self):
        for build in notices.INDEX["FEATURES"]:
            with self.subTest(build=build):
                output = "\n".join(notices.credits(build))
                for marker in ("Copyright 2018 The Chromium Authors",
                               "Copyright 2021 The Chromium Authors", "AccessKit LICENSE.chromium",
                               "SQLite 3.50.2", "SPIRV-Headers", "KHRONOS STANDARDS",
                               "Rust standard library 1.100.1", "library/core/src/unicode",
                               "LLVM Exceptions", "1991-2024 Unicode, Inc."):
                    self.assertIn(marker, output)
                for marker in ("Cantarell-Regular.ttf", "Understanding Limited", "Jakub Steiner",
                               "Copyright 2017 The Chromium Authors", "Copyright 2024 Zeeshan Ali Khan."):
                    self.assertEqual(marker in output, build == "linux")
                self.assertIn("Vulkan-Headers", output)
                self.assertIn("spirv.hpp", output)

    def test_credit_pins(self):
        with patch.dict(notices.CREDITS, common="bad"), self.assertRaises(ValueError):
            list(notices.credits("windows-vulkan"))
        with patch.object(notices, "HERE", self.root / "scripts"):
            (self.root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "future"')
            with self.assertRaisesRegex(ValueError, "Rust standard library"):
                list(notices.credits("linux"))
        with self.assertRaisesRegex(ValueError, "embedded credits"):
            list(notices.collect([dict(self.package, name="spirv")], {"package": []}))

    def test_archive_and_source_rejections(self):
        digest = self.archive_files({"../LICENSE": b"escape"})
        for checksum in ("bad", digest):
            with self.assertRaises(ValueError):
                notices.crate_files(self.package, checksum)
        with self.assertRaises(ValueError):
            list(notices.collect([dict(self.package, source=None)], {"package": []}))

    def test_transcribe_pins_and_notices(self):
        rev = notices.INDEX["TRANSCRIBE_REV"]
        source = notices.INDEX["TRANSCRIBE_SOURCE"]
        texts = {
            "LICENSE": b"MIT License\n\nCopyright (c) 2026 The transcribe.cpp authors\n" + b"a" * 600,
            "ggml/LICENSE": b"MIT License\n\nCopyright (c) 2023-2026 The ggml authors\n" + b"b" * 600,
            "src/third_party/miniz/LICENSE": b"Copyright 2013-2014 RAD Game Tools and Valve Software\n" + b"c" * 600,
            "src/third_party/silero_vad/LICENSE": b"MIT License\n\nCopyright (c) 2020-present Silero Team\n" + b"d" * 600,
        }
        package = dict(name="transcribe-cpp", version=notices.INDEX["TRANSCRIBE_VERSION"],
                       license="MIT",
                       manifest_path=str(self.root / "repo/bindings/rust/transcribe-cpp/Cargo.toml"),
                       source=source)
        Path(package["manifest_path"]).parent.mkdir(parents=True)
        (self.root / "repo/.git").mkdir()
        for name in sorted(notices.INDEX["TRANSCRIBE_PACKAGES"]):
            row = notices.INDEX["attribution"](dict(package, name=name))
            self.assertIn(f"[{name} {package['version']}]", row)
            self.assertIn(f"/blob/{rev}/LICENSE", row)
            self.assertIn(f"/blob/{rev}/ggml/LICENSE", row)
            self.assertIn(f"/blob/{rev}/src/third_party/miniz/LICENSE", row)
            self.assertIn(f"/blob/{rev}/src/third_party/silero_vad/LICENSE", row)
        for bad in (
            dict(package, source=source.replace(rev, "0" * 40)),
            dict(package, source=source.replace("?rev=" + rev, "?rev=main")),
            dict(package, name="transcribe-other"),
            dict(package, version="0.6.1"),
        ):
            with self.assertRaises(ValueError):
                notices.INDEX["attribution"](bad)

        files = {PurePosixPath(path): data for path, data in texts.items()}
        with patch.object(notices, "transcribe_files", return_value=files) as load:
            rows = list(notices.collect([package], {"package": []}))
            load.assert_called_once_with(self.root / "repo", rev)
        output, missing = notices.render("linux", rows)
        self.assertFalse(missing)
        for data in texts.values():
            self.assertEqual(output.count(data), 1)
        self.assertIn(f"Source: https://github.com/James-Wolfley/transcribe.cpp/tree/{rev}/bindings/rust/transcribe-cpp".encode(), output)
        for path in texts:
            self.assertIn(path.encode(), output)

        root_package = dict(package, name="transcribe-cpp-sys",
                            manifest_path=str(self.root / "repo/Cargo.toml"))
        with patch.object(notices, "transcribe_files", return_value=files) as load:
            root_rows = list(notices.collect([root_package], {"package": []}))
            load.assert_called_once_with(self.root / "repo", rev)
        root_output, root_missing = notices.render("linux", root_rows)
        self.assertFalse(root_missing)
        self.assertIn(f"Source: https://github.com/James-Wolfley/transcribe.cpp/tree/{rev}\n".encode(), root_output)

        with patch.object(notices, "git_file", side_effect=lambda _root, _rev, path: texts[path]), \
                patch.object(notices, "TRANSCRIBE_FILES",
                             {path: hashlib.sha256(data).hexdigest() for path, data in texts.items()}):
            self.assertEqual({str(path): data for path, data in notices.transcribe_files(self.root, rev).items()},
                             texts)
            with self.assertRaisesRegex(ValueError, "Unexpected transcribe.cpp notice"):
                with patch.object(notices, "TRANSCRIBE_FILES",
                                  {"LICENSE": "0" * 64}):
                    notices.transcribe_files(self.root, rev)
        with self.assertRaisesRegex(ValueError, "transcribe.cpp revision"):
            notices.transcribe_files(self.root, "0" * 40)

    def test_transcribe_license_document(self):
        document = (notices.HERE.parent / "docs/transcribe-license.txt").read_text()
        for marker in (
            "Copyright (c) 2026 The transcribe.cpp authors",
            "Copyright (c) 2023-2026 The ggml authors",
            "Copyright 2013-2014 RAD Game Tools and Valve Software",
            "Copyright (c) 2020-present Silero Team",
        ):
            self.assertIn(marker, document)

    def test_vendor_file_does_not_cover_parent(self):
        files = {PurePosixPath("vendor/LICENSE"): b"x" * 1000}
        records = [("demo", "1", "MIT", "url", files)]
        output, missing = notices.render("linux", records)
        self.assertEqual(missing, ["demo-1"])
        self.assertIn(b"DRAFT", output)
        (self.root / "demo-1.txt").write_bytes(b"original terms")
        output, missing = notices.render("linux", records, self.root)
        self.assertFalse(missing)
        self.assertIn(b"original terms", output)
        with self.assertRaises(ValueError):
            notices.render("linux", records, self.root, {"demo-1": "wrong"})

    def test_native_inventory_and_combined_scan(self):
        directory = self.root / "native"
        directory.mkdir()
        (directory / "z.txt").write_bytes(b"last\r\n")
        (directory / "a.txt").write_bytes(b"first")
        digest = hashlib.sha256(b"a.txt\0first\0z.txt\0last\r\n\0").hexdigest()
        args = argparse.Namespace(build="linux", native=directory, supplements=self.root,
                                  build_root=[], forbid=[])
        records = [("demo", "1", "MIT", "url", {PurePosixPath("LICENSE"): b"x" * 500})]
        with patch.dict(COMBINE["NATIVE"], linux=digest), \
                patch.dict(notices.INDEX, metadata=lambda _: {}, dependencies=lambda _: [self.package]), \
                patch.dict(COMBINE["combine"].__globals__, collect=lambda *_: records,
                           source_notice=lambda _: b"MPL source fixture"):
            data = COMBINE["combine"](args)
            self.assertIn(b"attribution index: linux", data)
            self.assertIn(b"Cantarell-Regular.ttf", data)
            self.assertIn(b"Rust standard library 1.100.1", data)
            self.assertIn((notices.HERE.parent / "docs/llama-unicode.txt").read_bytes(), data)
            self.assertIn(b"x" * 500, data)
            self.assertIn(b"first\n\n===== z.txt =====\nlast\r\n\n", data)
            self.assertIn(b"Built with Llama", data)
            self.assertTrue(data.endswith(b"MPL source fixture"))
            args.forbid = ["Cantarell-Regular.ttf"]
            with self.assertRaises(ValueError):
                COMBINE["combine"](args)
            args.forbid = ["last"]
            with self.assertRaises(ValueError):
                COMBINE["combine"](args)
            with self.assertRaises(ValueError):
                COMBINE["native"]("windows-vulkan", directory)
            (directory / "a.txt").write_bytes(b"changed")
            with self.assertRaises(ValueError):
                COMBINE["native"]("linux", directory)
            (directory / "a.txt").unlink()
            with self.assertRaises(ValueError):
                COMBINE["native"]("linux", directory)
            (directory / "a.txt").symlink_to(directory / "z.txt")
            with self.assertRaises(ValueError):
                COMBINE["native"]("linux", directory)

    def test_windows_runtime_pins(self):
        archive = self.root / "test.zip"
        pins = {}
        with zipfile.ZipFile(archive, "w") as bundle:
            for name in ("onnxruntime.dll", "onnxruntime_providers_shared.dll",
                         "sherpa-onnx-c-api.dll", "sherpa-onnx-cxx-api.dll"):
                bundle.writestr(name, b"dll")
                pins[name] = hashlib.sha256(b"dll").hexdigest()
        runtime = notices.INDEX["runtime"]
        self.assertEqual(len(runtime(archive, pins)), 4)
        with zipfile.ZipFile(archive, "a") as bundle:
            bundle.writestr("unexpected.dll", b"dll")
        with self.assertRaises(ValueError):
            runtime(archive, pins)
        with self.assertRaises(ValueError):
            runtime(archive, COMBINE["DLLS"])

    def test_no_output_on_missing_or_private_text(self):
        args = argparse.Namespace(build="linux", draft=False, supplements=self.root,
                                  build_root=[], forbid=["PRIVATE-VALUE"])
        with patch.dict(notices.INDEX, metadata=lambda _: {}, dependencies=lambda _: []), \
                patch.object(notices, "collect", return_value=[("demo", "1", "MIT", "url", {})]), \
                patch("sys.stdout") as stdout, patch("sys.stderr", new_callable=io.StringIO) as stderr:
            self.assertEqual(notices.generate(args), 1)
            self.assertIn("Missing", stderr.getvalue())
            (self.root / "demo-1.txt").write_bytes(b"private-value")
            args.draft = True
            self.assertEqual(notices.generate(args), 1)
            self.assertIn("privacy", stderr.getvalue())
            self.assertNotIn("private-value", stderr.getvalue())
            stdout.buffer.write.assert_not_called()


if __name__ == "__main__":
    unittest.main()
