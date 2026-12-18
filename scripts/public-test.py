"""Run with python3 scripts/public-test.py on a Linux build host."""

from pathlib import Path
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile


SCRIPTS = Path(__file__).resolve().parent


class Privacy(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def run_command(self, *args, success=True):
        result = subprocess.run(args, cwd=self.root, capture_output=True, text=True,
                                env={**os.environ, "USER": "fixture-login",
                                     "UNRELATED_PRIVATE_VALUE": "fixture-login",
                                     "PUBLIC_TOOLCHAIN": ".toolchain",
                                     "CROSS_TOOLS": "target/cross-tools"})
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return result.stderr

    def test_raw(self):
        path = self.root / "fixture"
        for value in [b"/home/unknown/", b"C:\\Users\\Unknown", b"FIXTURE-Login",
                      b"/private/source", b"additional-token", os.fsencode(self.root)]:
            for encoding in ("utf8", "utf-16le", "utf-16be"):
                path.write_bytes(b"\x00" * (2**20 - 3) + value.decode().encode(encoding))
                error = self.run_command(sys.executable, SCRIPTS / "public-scan.py",
                                         "--build-root", "/private/source",
                                         "--forbid", "additional-token", path, success=False)
                self.assertIn("at byte", error)
                self.assertNotIn(value.decode(), error)

    def test_archive(self):
        path = self.root / "payload.zip"
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("kova.exe", b"MZ fixture")
            archive.writestr("runtime.dll", b"\x00fixture-login")
        error = self.run_command(sys.executable, SCRIPTS / "public-scan.py", path, success=False)
        self.assertIn("ZIP member 1", error)

    def test_release_driver(self):
        scripts = self.root / "scripts"
        scripts.mkdir()
        for name in ("public-scan.py", "public-build.sh"):
            shutil.copy(SCRIPTS / name, scripts)
        (scripts / "cargo").write_text("""#!/bin/bash
set -eu
[[ $PWD == /src && $HOME == /build && $USER == builder && $(id -un) == builder ]]
[[ -z ${UNRELATED_PRIVATE_VALUE:-} && ! -e .git && ! -e target ]]
[[ $* == 'build --release --locked -p kova-app --features kova-voice/orpheus-cuda' ]]
mkdir -p target/release
clang++ $CXXFLAGS /src/main.cpp -o target/release/kova
""")
        (scripts / "cross-windows.sh").write_text("""#!/bin/bash
set -eu
[[ $CROSS_BACKEND == cuda && $PWD == /src ]]
mkdir -p target/packages
python3 - <<'PY'
import zipfile
with zipfile.ZipFile("target/packages/kova-windows-x64-cuda.zip", "w") as z:
    z.writestr("kova.exe", b"MZ fixture")
PY
""")
        for name in ("cargo", "cross-windows.sh"):
            (scripts / name).chmod(0o755)
        (self.root / ".toolchain").mkdir()
        (self.root / "main.cpp").write_text('#include <stdio.h>\nint main(){puts(__FILE__);}')
        self.run_command("git", "init", "-b", "prod")
        self.run_command("git", "add", "scripts", "main.cpp")
        self.run_command("git", "-c", "user.name=fixture", "-c", "user.email=test@example.invalid",
                         "commit", "--no-gpg-sign", "-m", "fixture")
        build = scripts / "public-build.sh"
        out = self.root / "target/public"
        error = self.run_command(build, "linux", "cuda", "--forbid", "main.cpp", success=False)
        self.assertIn("additional identifier", error)
        self.assertFalse((out / "linux-cuda/kova").exists())
        self.run_command(build, "linux", "cuda")
        binary = out / "linux-cuda/kova"
        self.assertIn(subprocess.check_output([binary]).strip(), (b"main.cpp", b"./main.cpp"))
        self.run_command(build, "windows", "cuda")
        self.assertTrue(zipfile.is_zipfile(out / "windows-cuda/kova-windows-x64-cuda.zip"))


if __name__ == "__main__":
    unittest.main()
