"""Offline release checks: python3 -B scripts/release_test.py"""

import argparse
import base64
import json
import runpy
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import release as r


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name)
        self.root = self.base / "repo"
        self.root.mkdir()
        self.enterContext(patch.object(r, "ROOT", self.root))
        # Public RFC 8032 section 7.1 test vector 1, encoded as PKCS#8.
        self.key = self.base / "fixture.pem"
        seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
        der = bytes.fromhex("302e020100300506032b657004220420") + seed
        self.key.write_text(f"-----BEGIN PRIVATE KEY-----\n{r.b64(der)}\n-----END PRIVATE KEY-----\n")
        self.key.chmod(0o600)
        self.pin = r.public_key(self.key)
        for path, text in (
            (r.PIN, self.pin),
            ("LICENSE", "Kova license"),
            ("Cargo.toml", '[workspace.package]\nversion = "1.2.3"'),
            ("docs/windows.md", "Windows"),
            ("scripts/install-tts-engines.py", "# installer"),
            (".gitignore", "/target"),
        ):
            file = self.root / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(text)
        r.git("init", "-q", "-b", "main")
        r.git("add", ".")
        r.git("-c", "user.email=test@example.org", "-c", "user.name=Test",
              "-c", "commit.gpgsign=false", "commit", "-qm", "fixture")
        r.git("switch", "-qc", "prod")
        self.args = argparse.Namespace(
            verified_commit=r.git("rev-parse", "HEAD"), version="1.2.3", key=self.key,
            checksums=self.base / "sha256", days=30, private_user=["PrivateBuilder"],
        )
        self.out = self.root / "target/releases/v1.2.3"
        self.binary = self.root / r.INPUTS[r.LINUX]
        self.binary.parent.mkdir(parents=True)
        self.notices = self.root / r.LINUX_TEXTS[1]
        self.notices.parent.mkdir(parents=True)
        self.notices.write_text("Linux license texts")
        subprocess.run(["cc", "-x", "c", "-", "-o", self.binary], text=True, check=True,
                       input=f'#include <stdio.h>\nconst char pin[]="{self.pin}";\n'
                             'int main(){puts("kova 1.2.3");}\n')
        for backend in ("cpu", "vulkan", "cuda"):
            self.windows(backend)
        self.hashes()

    def windows(self, backend, extra=None):
        path = self.root / r.INPUTS[f"windows-x86_64-{backend}"]
        path.parent.mkdir(parents=True, exist_ok=True)
        files = dict.fromkeys(r.package.RUNTIME, b"dll")
        files.update({"LICENSE": "Kova license", r.package.NOTICES: f"{backend} notices"})
        files["install-tts-engines.py"] = "# installer"
        files.update({"windows.md": "Windows", "kova.exe": f"Kova v1.2.3 {self.pin} {backend}"})
        if backend == "cuda":
            files.update({prefix + "12.dll": b"dll" for prefix in r.package.CUDA})
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, data in (files | (extra or {})).items():
                if data is not None:
                    archive.writestr(name, data)

    def hashes(self):
        self.args.checksums.write_text("".join(
            f"{r.digest(self.root / path)}  {path}\n" for path in (*r.INPUTS.values(), *r.LINUX_TEXTS)
        ))

    def verify(self, envelope):
        payload = self.base / "payload"
        sig = self.base / "sig"
        payload.write_bytes(base64.b64decode(envelope["payload"]))
        sig.write_bytes(base64.b64decode(envelope["signature"]))
        subprocess.check_output(["openssl", "pkeyutl", "-verify", "-inkey", self.key,
                                 "-rawin", "-in", payload, "-sigfile", sig])
        return json.loads(payload.read_bytes())

    def test_legacy(self):
        output = subprocess.check_output([
            "python3", Path(__file__).with_name("release-manifest.py"), "--key", self.key,
            "--binary", self.binary, "--url", "https://localhost/",
        ])
        self.assertEqual(self.verify(json.loads(output))["version"], "1.2.3")
        with patch("sys.argv", ["release-manifest.py", "--key", str(self.key),
                                "--binary", str(self.binary), "--url", "https://localhost/"]), \
                patch("argparse.ArgumentParser.error", side_effect=ValueError), \
                patch.object(r, "sign") as sign, self.assertRaises(ValueError):
            runpy.run_path(str(Path(__file__).with_name("release-manifest.py")), run_name="__main__")
        sign.assert_not_called()

    def test_stage(self):
        def imports(file):
            if file.name != "kova.exe":
                return set()
            backend = file.read_text().split()[-1]
            names = {"onnxruntime.dll", "sherpa-onnx-c-api.dll"}
            if backend != "cpu":
                names.add("vulkan-1.dll")
            if backend == "cuda":
                names.add("cudart64_12.dll")
            return names

        with patch.object(r.package, "imports", imports), patch("builtins.print"):
            r.stage(self.args)
        self.assertEqual(len(list(self.out.iterdir())), 10)
        for source in r.LINUX_TEXTS:
            self.assertEqual((self.out / source.name).read_bytes(), (self.root / source).read_bytes())
        for target, path in r.INPUTS.items():
            manifest = self.out / f"kova-{target}.json"
            payload = self.verify(json.loads(manifest.read_bytes()))
            artifact = self.out / ("kova-linux-x86_64" if target == r.LINUX else path.name)
            self.assertEqual(payload["target"], target)
            self.assertEqual(payload["url"], f"{r.DOWNLOAD}/v1.2.3/{artifact.name}")
            self.assertEqual(payload["sha256"], r.digest(artifact))
            self.assertEqual(payload["size"], artifact.stat().st_size)
        with self.assertRaisesRegex(ValueError, "already exists"):
            r.stage(self.args)

    def test_modified_installer(self):
        self.windows("cpu", {"install-tts-engines.py": "# changed"})
        self.hashes()
        with self.assertRaisesRegex(ValueError, "Wrong bundled speech installer"):
            r.stage(self.args)
        self.assertFalse(self.out.exists())

    def test_linux_notices_required_before_signing(self):
        with patch.object(r, "sign") as sign:
            self.notices.write_text("unreviewed change")
            with self.assertRaisesRegex(ValueError, "checksum"):
                r.stage(self.args)
            self.notices.write_text("PrivateBuilder")
            self.hashes()
            with self.assertRaisesRegex(ValueError, "Private path"):
                r.stage(self.args)
            self.notices.unlink()
            with self.assertRaisesRegex(ValueError, "notice file"):
                r.stage(self.args)
            self.notices.symlink_to(self.root / "LICENSE")
            with self.assertRaisesRegex(ValueError, "notice file"):
                r.stage(self.args)
            sign.assert_not_called()
        self.assertFalse(self.out.exists())

    def test_windows_notices_required_before_signing(self):
        notices = r.package.NOTICES
        for change, error in (
            ({"LICENSE": None}, "contents"),
            ({notices: None}, "contents"),
            ({"LICENSE": "unrelated"}, "Wrong bundled license"),
            ({"LICENSE": "x" * 65537}, "Oversized"),
            ({notices: "x" * (16 * 1024**2 + 1)}, "Oversized"),
            ({notices: "  \n"}, "UTF-8"),
            ({notices: b"\x00"}, "UTF-8"),
            ({notices: "PrivateBuilder"}, "Private path"),
            ({notices: self.key.read_bytes()}, "Private key"),
        ):
            self.windows("cuda", change)
            self.hashes()
            with patch.object(r, "sign") as sign, patch.object(r.package, "runtime_files"):
                with self.assertRaisesRegex(ValueError, error):
                    r.stage(self.args)
                sign.assert_not_called()
            self.assertFalse(self.out.exists())

    def test_backend_mismatch(self):
        with patch.object(r.package, "imports", return_value={
            "onnxruntime.dll", "sherpa-onnx-c-api.dll", "vulkan-1.dll",
        }), self.assertRaisesRegex(ValueError, "Vulkan imports"):
            r.stage(self.args)
        self.assertFalse(self.out.exists())

    def test_prod_checks(self):
        for change in ({"version": "1.2.4"}, {"version": "1.2.3-rc"}, {"verified_commit": "HEAD"}):
            with patch.dict(vars(self.args), change), self.assertRaises(ValueError):
                r.stage(self.args)
        with patch.object(r, "public_key", return_value="wrong"), self.assertRaisesRegex(ValueError, "pin"):
            r.stage(self.args)
        r.git("switch", "-q", "main")
        with self.assertRaisesRegex(ValueError, "prod"):
            r.stage(self.args)
        self.assertFalse(self.out.exists())

    def test_limits(self):
        with self.binary.open("wb") as file:
            file.truncate(512 * 1024**2 + 1)
            with self.assertRaisesRegex(ValueError, "size"):
                r.digest(self.binary)
            file.truncate(1024**3 + 1)
            with self.assertRaisesRegex(ValueError, "size"):
                r.digest(self.binary, 1024)

    def test_reject_unverified_or_unsafe_files(self):
        self.windows("cpu", {"unexpected.pem": "secret"})
        with self.assertRaisesRegex(ValueError, "checksum"):
            r.stage(self.args)
        for change, error in (
            ({"unexpected.pem": "secret"}, "contents"),
            ({"../kova.exe": "bad"}, "contents"),
            ({"kova.exe": f"Kova v1.2.30 {self.pin}"}, "version"),
            ({"kova.exe": "Kova v1.2.3"}, "pin"),
            ({"onnxruntime.dll": self.key.read_bytes()}, "Private key"),
            ({"onnxruntime.dll": "/home/someone/build"}, "Private path"),
            ({"onnxruntime.dll": r"C:\Users\Someone".encode("utf-16le")}, "Private path"),
            ({"onnxruntime.dll": "privatebuilder"}, "Private path"),
        ):
            self.windows("cpu", change)
            self.hashes()
            with self.assertRaisesRegex(ValueError, error):
                r.stage(self.args)
            self.assertFalse(self.out.exists())


if __name__ == "__main__":
    unittest.main()
