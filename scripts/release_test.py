"""Offline release checks: python3 -B scripts/release_test.py"""

import argparse
import base64
import hashlib
import io
import json
import re
import runpy
import subprocess
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import release as r
import linux_abi


class ReleaseTests(unittest.TestCase):
    def test_prerelease_order(self):
        versions = ["0.1.0-alpha.9", "0.1.0-alpha.10", "0.1.0-beta.1", "0.1.0-rc.1", "0.1.0", "0.1.1-dev.1"]
        self.assertEqual(sorted(reversed(versions), key=r.precedence), versions)
        for invalid in ["1.0.0-alpha.01", "1.0.0-dev", "1.0.0+local", "1.0.0-test.1"]:
            with self.assertRaises(ValueError):
                r.precedence(invalid)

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
        self.mpl = r.mpl_files("v1.2.3")
        archive, notice, sums = [self.root / f for f in self.mpl]
        archive.parent.mkdir(parents=True)
        self.access = f"{r.SOURCE}/v1.2.3/docs/third-party/{archive.name}\n"
        notice.write_text(self.access)
        self.enterContext(patch.object(r, "MPL_TREE", self.sources()))
        r.git("add", "docs/third-party")
        r.git("-c", "user.email=test@example.org", "-c", "user.name=Test",
              "-c", "commit.gpgsign=false", "commit", "-qm", "source archive")
        r.git("branch", "-f", "main", "HEAD")
        self.args.verified_commit = r.git("rev-parse", "HEAD")
        self.notices.write_text("Linux license texts\n" + self.access)
        subprocess.run(["cc", "-x", "c", "-", "-o", self.binary], text=True, check=True,
                       input=f'#include <stdio.h>\nconst char pin[]="{self.pin}";\n'
                             f'const char feed[]="{r.FEED}/kova-{r.LINUX}.json";\n'
                             'int main(int argc,char **argv){if(argc==2 && argv[1][0]==\'l\')'
                             f'puts("Kova license\\nLinux license texts\\n{self.access.strip()}");'
                             'else puts("kova 1.2.3");}\n')
        from native_inputs import WINDOWS
        pins = self.root / "target/native/windows/SHA256SUMS"
        pins.parent.mkdir(parents=True)
        pins.write_text("".join(f"{hashlib.sha256(b'dll').hexdigest()}  {name}\n" for name in sorted(WINDOWS)))
        self.windows()
        self.hashes()

    def sources(self, source=b"source fixture"):
        archive, notice, sums = [self.root / f for f in self.mpl]
        line = f"{hashlib.sha256(source).hexdigest()}  source.rs\n".encode()
        index = f"{r.digest(notice)}  MPL-SOURCES.txt\n".encode() + line
        with tarfile.open(archive, "w:gz") as tar:
            for name, data in [(notice.name, notice.read_bytes()), ("source.rs", source), ("SHA256SUMS", index)]:
                info = tarfile.TarInfo(f"kova-mpl-sources-v1.2.3/{name}")
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
        tracked = self.root / "docs/third-party" / archive.name
        tracked.parent.mkdir(parents=True, exist_ok=True)
        if not tracked.exists():
            tracked.write_bytes(archive.read_bytes())
        sums.write_text("".join(f"{r.digest(p)}  {p.name}\n" for p in (archive, notice)))
        return hashlib.sha256(line).hexdigest()

    def test_rehashed_source_substitution(self):
        self.sources(b"wrong sources")
        self.hashes()
        with patch.object(r, "sign") as sign, patch.object(r.package, "runtime_files"):
            with self.assertRaisesRegex(ValueError, "Unexpected MPL source tree"):
                r.stage(self.args)
            sign.assert_not_called()
        self.assertFalse(self.out.exists())

    def test_changed_dll_with_updated_zip_hash(self):
        self.windows({"onnxruntime.dll": b"other build"})
        self.hashes()
        with patch.object(r, "sign") as sign, patch.object(r.package, "runtime_files"):
            with self.assertRaisesRegex(ValueError, "Unreviewed Windows DLL"):
                r.stage(self.args)
            sign.assert_not_called()
        self.assertFalse(self.out.exists())

    def windows(self, extra=None):
        path = self.root / r.INPUTS[r.WINDOWS]
        path.parent.mkdir(parents=True, exist_ok=True)
        files = dict.fromkeys(r.package.RUNTIME, b"dll")
        files.update({"LICENSE": "Kova license", r.package.NOTICES: "Vulkan notices\n" + self.access})
        files.update({"windows.md": "Windows",
                      "kova.exe": f"Kova v1.2.3 {self.pin} {r.FEED}/kova-{r.WINDOWS}.json"})
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, data in (files | (extra or {})).items():
                if data is not None:
                    archive.writestr(name, data)
        self.setup_exe()

    def setup_exe(self):
        archive = self.root / r.INPUTS[r.WINDOWS]
        stub = bytearray(64)
        stub[:2] = b"MZ"
        stub[60:64] = (64).to_bytes(4, "little")
        stub = bytes(stub) + b"PE\0\0\x64\x86" + b"\0" * 64
        path = self.root / r.WINDOWS_EXE
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("wb") as output:
            output.write(stub)
            output.write(archive.read_bytes())
            output.write(r.package.FOOTER.pack(r.package.FOOTER_MAGIC, len(stub), archive.stat().st_size))

    def hashes(self):
        self.args.checksums.write_text("".join(
            f"{r.digest(self.root / path)}  {path}\n"
            for path in (*r.INPUTS.values(), r.WINDOWS_EXE, *r.LINUX_TEXTS, *self.mpl)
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
        self.assertEqual(self.verify(json.loads(output))["target"], r.LINUX)
        with patch("sys.argv", ["release-manifest.py", "--key", str(self.key),
                                "--binary", str(self.binary), "--url", "https://localhost/"]), \
                patch("argparse.ArgumentParser.error", side_effect=ValueError), \
                patch.object(r, "sign") as sign, self.assertRaises(ValueError):
            runpy.run_path(str(Path(__file__).with_name("release-manifest.py")), run_name="__main__")
        sign.assert_not_called()

    def test_reject_incompatible_linux_before_execution(self):
        with patch.object(r, "check_linux_version_requirements", side_effect=ValueError("GLIBC_2.36")), \
                patch.object(r, "linux_version") as run, patch.object(r, "sign") as sign:
            with self.assertRaisesRegex(ValueError, "GLIBC_2.36"):
                r.stage(self.args)
            run.assert_not_called()
            sign.assert_not_called()
            self.assertFalse(self.out.exists())

    def test_stage(self):
        def imports(file):
            if file.name != "kova.exe":
                return set()
            return {"onnxruntime.dll", "sherpa-onnx-c-api.dll", "vulkan-1.dll"}

        with patch.object(r.package, "imports", imports), patch("builtins.print"):
            r.stage(self.args)
        self.assertEqual({p.name for p in self.out.iterdir()}, {
            "kova-linux-x64", "kova-linux-x86_64.json",
            "kova-windows-x64.exe", "kova-windows-x64.zip",
            "kova-windows-x86_64-vulkan.json",
        })
        self.assertEqual((self.out / "kova-windows-x64.exe").read_bytes(),
                         (self.root / r.WINDOWS_EXE).read_bytes())
        self.assertEqual(subprocess.check_output([self.out / "kova-linux-x64", "licenses"]),
                         b"\n".join((self.root / p).read_bytes() for p in r.LINUX_TEXTS))
        for target, path in r.INPUTS.items():
            manifest = self.out / f"kova-{target}.json"
            payload = self.verify(json.loads(manifest.read_bytes()))
            artifact = self.out / ("kova-linux-x64" if target == r.LINUX else path.name)
            self.assertEqual(payload["target"], target)
            self.assertEqual(payload["url"], f"{r.DOWNLOAD}/v1.2.3/{artifact.name}")
            self.assertEqual(payload["sha256"], r.digest(artifact))
            self.assertEqual(payload["size"], artifact.stat().st_size)
        with self.assertRaisesRegex(ValueError, "already exists"):
            r.stage(self.args)

    def test_windows_setup_required_and_scanned(self):
        exe = self.root / r.WINDOWS_EXE
        original = exe.read_bytes()
        with patch.object(r, "sign") as sign, patch.object(r.package, "runtime_files"):
            self.args.checksums.write_text("".join(
                line for line in self.args.checksums.read_text().splitlines(True)
                if not line.endswith(f"  {r.WINDOWS_EXE}\n")
            ))
            with self.assertRaisesRegex(ValueError, "Expected checksums"):
                r.stage(self.args)
            self.hashes()
            exe.write_bytes(original + b"\0")
            with self.assertRaisesRegex(ValueError, "checksum"):
                r.stage(self.args)
            exe.write_bytes(b"MZ PrivateBuilder" + original[2:])
            self.hashes()
            with self.assertRaisesRegex(ValueError, "Private path"):
                r.stage(self.args)
            exe.write_bytes(b"MZ " + self.key.read_bytes() + original[70:])
            self.hashes()
            with self.assertRaisesRegex(ValueError, "Private key"):
                r.stage(self.args)
            sign.assert_not_called()
        self.assertFalse(self.out.exists())

    def test_windows_setup_matches_verified_zip(self):
        exe = self.root / r.WINDOWS_EXE
        original = exe.read_bytes()
        with exe.open("rb") as source:
            source.seek(-r.package.FOOTER.size, 2)
            _, offset, _ = r.package.FOOTER.unpack(source.read(r.package.FOOTER.size))
        with patch.object(r, "sign") as sign, patch.object(r.package, "runtime_files"):
            changed = bytearray(original)
            changed[offset] ^= 0xff
            exe.write_bytes(changed)
            self.hashes()
            with self.assertRaisesRegex(ValueError, "payload mismatch"):
                r.stage(self.args)
            exe.write_bytes(original[:-1] + bytes([original[-1] ^ 0xff]))
            self.hashes()
            with self.assertRaisesRegex(ValueError, "setup footer"):
                r.stage(self.args)
            sign.assert_not_called()
        self.assertFalse(self.out.exists())

    def test_mpl_required_before_signing(self):
        with patch.object(r, "sign") as sign, patch.object(r.package, "runtime_files"):
            self.windows({r.package.NOTICES: "missing source access"})
            self.hashes()
            with self.assertRaisesRegex(ValueError, "Missing MPL"):
                r.stage(self.args)
            (self.root / self.mpl[0]).write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "MPL checksum mismatch"):
                r.stage(self.args)
            self.hashes()
            with self.assertRaisesRegex(ValueError, "Wrong MPL checksum"):
                r.stage(self.args)
            sign.assert_not_called()

    def test_linux_notices_required_before_signing(self):
        with patch.object(r, "sign") as sign:
            self.notices.write_text("different reviewed text\n" + self.access)
            self.hashes()
            with self.assertRaisesRegex(ValueError, "Wrong bundled Linux licenses"):
                r.stage(self.args)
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
            self.windows(change)
            self.hashes()
            with patch.object(r, "sign") as sign, patch.object(r.package, "runtime_files"):
                with self.assertRaisesRegex(ValueError, error):
                    r.stage(self.args)
                sign.assert_not_called()
            self.assertFalse(self.out.exists())

    def test_backend_mismatch(self):
        voice = {"onnxruntime.dll", "sherpa-onnx-c-api.dll"}
        for imports, error in (
            (voice, "Vulkan imports"),
            (voice | {"vulkan-1.dll", "cublas64_13.dll"}, "CUDA imports"),
        ):
            with patch.object(r.package, "imports", return_value=imports), self.assertRaisesRegex(ValueError, error):
                r.stage(self.args)
        self.binary.write_bytes(self.binary.read_bytes().replace(r.FEED.encode(), b"x" * len(r.FEED)))
        self.hashes()
        with self.assertRaisesRegex(ValueError, "public Vulkan feed"):
            r.stage(self.args)
        self.assertFalse(self.out.exists())

    def test_reject_extra_build_hashes(self):
        with self.args.checksums.open("a") as hashes:
            hashes.write("0" * 64 + "  target/public/windows-cpu/kova-windows-x64-cpu.zip\n")
        with self.assertRaisesRegex(ValueError, "both Vulkan builds"):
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
        self.windows({"unexpected.pem": "secret"})
        with self.assertRaisesRegex(ValueError, "checksum"):
            r.stage(self.args)
        for change, error in (
            ({"unexpected.pem": "secret"}, "contents"),
            ({"cudart64_13.dll": "runtime"}, "contents"),
            ({"kova.exe": f"Kova v1.2.3 {self.pin}"}, "public Vulkan feed"),
            ({"../kova.exe": "bad"}, "contents"),
            ({"kova.exe": f"Kova v1.2.30 {self.pin}"}, "version"),
            ({"kova.exe": "Kova v1.2.3"}, "pin"),
            ({"onnxruntime.dll": self.key.read_bytes()}, "Private key"),
            ({"onnxruntime.dll": "/home/someone/build"}, "Private path"),
            ({"onnxruntime.dll": r"C:\Users\Someone".encode("utf-16le")}, "Private path"),
            ({"onnxruntime.dll": "privatebuilder"}, "Private path"),
        ):
            self.windows(change)
            self.hashes()
            with self.assertRaisesRegex(ValueError, error):
                r.stage(self.args)
            self.assertFalse(self.out.exists())


class VersionNeedsTests(unittest.TestCase):
    def fixture(self, *names):
        entries = "".join(
            f"  0x{16 * (i + 1):04x}:   Name: {name}  Flags: none  Version: {i + 2}\n"
            for i, name in enumerate(names)
        )
        return (
            "Version needs section '.gnu.version_r' contains 1 entry:\n"
            " Addr: 0x0  Offset: 0x0  Link: 1 (.dynstr)\n"
            f"  000000: Version: 1  File: libc.so.6  Cnt: {len(names)}\n" + entries
        )

    def test_elf_version_limits(self):
        for name in (
            "GLIBC_2.2.5", "GLIBC_2.9", "GLIBC_2.35", "GLIBC_2.35.0",
            "GLIBCXX_3.4.9", "GLIBCXX_3.4.30", "GLIBCXX_3.4.30.0",
            "CXXABI_1.3.9", "CXXABI_1.3.13", "GCC_3.0",
        ):
            linux_abi.check_elf_version_requirements(self.fixture("GLIBC_2.2.5", name))
        for name in (
            "GLIBC_2.36", "GLIBC_2.100", "GLIBC_2.35.1",
            "GLIBCXX_3.4.31", "GLIBCXX_3.4.100", "GLIBCXX_3.5",
            "CXXABI_1.3.14", "CXXABI_1.4",
        ):
            with self.assertRaisesRegex(ValueError, re.escape(name)):
                linux_abi.check_elf_version_requirements(self.fixture("GLIBC_2.2.5", name))

    def test_elf_version_requirements_required(self):
        for output in (
            "",
            "There are no version sections in this file.\n",
            "Version needs section '.gnu.version_r' contains 0 entries:\n",
            self.fixture("GCC_3.0"),
        ):
            with self.assertRaisesRegex(ValueError, "Missing ELF version requirements"):
                linux_abi.check_elf_version_requirements(output)
        malformed = self.fixture("GLIBC_2.2.5").replace("Flags: none", "Flags none")
        for output in (
            malformed,
            self.fixture("GLIBC_2.35", "GLIBC_2.36").rsplit("\n", 2)[0],
            self.fixture("GLIBC_PRIVATE"),
            self.fixture("GLIBC_ABI_DT_RELR"),
            self.fixture("GLIBC_2.x"),
        ):
            with self.assertRaisesRegex(ValueError, "Unreadable ELF version requirements"):
                linux_abi.check_elf_version_requirements(output)

    def test_linux_version_requirements_command(self):
        with patch.object(linux_abi.subprocess, "check_output", side_effect=OSError("missing")) as run:
            with self.assertRaisesRegex(ValueError, "Unreadable ELF version requirements: binary"):
                linux_abi.check_linux_version_requirements(Path("binary"))
            self.assertEqual(run.call_args.args[0][0], "readelf")
        with patch.object(linux_abi.subprocess, "check_output", return_value=self.fixture("GLIBC_2.35")) as run:
            linux_abi.check_linux_version_requirements(Path("binary"))
            self.assertEqual(run.call_args.args[0][:3], ["readelf", "--version-info", "--wide"])
        with patch.object(linux_abi.subprocess, "check_output",
                          side_effect=subprocess.CalledProcessError(1, "readelf")):
            with self.assertRaisesRegex(ValueError, "Unreadable ELF version requirements"):
                linux_abi.check_linux_version_requirements(Path("binary"))


if __name__ == "__main__":
    unittest.main()
