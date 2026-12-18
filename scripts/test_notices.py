"""Run with python3 scripts/test_notices.py."""

import argparse
import hashlib
import io
from pathlib import Path, PurePosixPath
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import notices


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
        self.assertEqual(output.count(b"credit"), 1)
        self.assertNotIn(b"ignored", output)
        self.assertNotIn(str(self.root).encode(), output)

    def test_archive_and_source_rejections(self):
        digest = self.archive_files({"../LICENSE": b"escape"})
        for checksum in ("bad", digest):
            with self.assertRaises(ValueError):
                notices.crate_files(self.package, checksum)
        with self.assertRaises(ValueError):
            list(notices.collect([dict(self.package, source=None)], {"package": []}))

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
