"""Run with python3 scripts/public-test.py on a Linux build host."""

from pathlib import Path
import hashlib
import native_inputs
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

    def test_upstream_strings(self):
        path = self.root / "fixture"
        scan = (sys.executable, SCRIPTS / "public-scan.py", path)
        for prefix, marker in [(b"", b"/home/runner/work/sherpa-onnx/sherpa-onnx/"),
                               (b"/org/a11y/atspi/accessible", b"/root/org/a11y/atspi/accessible/")]:
            value = b"\0" * (2**20 - len(prefix) - 8) + prefix + marker
            path.write_bytes(value)
            self.run_command(*scan)
            for bad in [value[:-1], value + b"/home/private", value + b"/root/private"]:
                path.write_bytes(bad)
                self.run_command(*scan, success=False)
            path.write_bytes(value)
            self.run_command(*scan, "--forbid", marker.decode(), success=False)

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
        for name in ("public-scan.py", "public-build.sh", "native_inputs.py",
                     "linux-builder.sh", "linux_abi.py"):
            shutil.copy(SCRIPTS / name, scripts)
        (scripts / "cargo").write_text("""#!/bin/bash
set -eu
[[ $PWD == /src && $HOME == /build && $USER == builder && $(id -un) == builder ]]
[[ -z ${UNRELATED_PRIVATE_VALUE:-} && ! -e .git ]]
if [[ -n ${KOVA_LINUX_NOTICES:-} ]]; then
    [[ $(cat "$KOVA_LINUX_NOTICES") == reviewed ]]
    [[ ! -e target/notices/linux-vulkan/private ]]
else
    [[ ! -e target ]]
fi
[[ $(cat "$KOVA_REVIEWED_LIB_DIR/libonnxruntime.a") == linux ]]
[[ ! -e $KOVA_REVIEWED_LIB_DIR/private ]]
[[ $(getconf GNU_LIBC_VERSION) == 'glibc 2.35' ]]
[[ $* == 'build --release --locked --offline -p kova-app' ]]
mkdir -p target/release
clang++ $CXXFLAGS /src/main.cpp -o target/release/kova
""")
        (scripts / "cross-windows.sh").write_text("""#!/bin/bash
set -eu
[[ $PWD == /src ]]
[[ $(cat "$KOVA_REVIEWED_LIB_DIR/onnxruntime.dll") == windows ]]
[[ ! -e $KOVA_REVIEWED_LIB_DIR/private ]]
[[ $(cat target/notices/windows-vulkan/THIRD-PARTY-NOTICES.txt) == reviewed ]]
[[ ! -e target/notices/windows-vulkan/private ]]
mkdir -p target/packages
python3 - <<'PY'
import zipfile
from pathlib import Path
with zipfile.ZipFile("target/packages/kova-windows-x64.zip", "w") as z:
    z.writestr("kova.exe", b"MZ fixture")
Path("target/packages/kova-windows-x64.exe").write_bytes(b"MZ fixture setup")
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
        for platform in ("linux", "windows"):
            for backend in ("cpu", "cuda"):
                error = self.run_command(build, platform, backend, success=False)
                self.assertIn("Public builds require Vulkan", error)
                self.assertFalse((out / f"{platform}-{backend}").exists())
            inputs = self.root / "target/native" / platform
            self.run_command(build, platform, success=False)
            lib = inputs / "lib"
            lib.mkdir(parents=True)
            (lib / "private").write_text("unrelated")
            names = native_inputs.LINUX if platform == "linux" else native_inputs.WINDOWS
            digest = hashlib.sha256(platform.encode()).hexdigest()
            for name in names:
                (lib / name).write_text(platform)
            (inputs / "SHA256SUMS").write_text("".join(f"{digest}  {name}\n" for name in sorted(names)))
            (lib / name).write_text("tampered")
            self.assertIn("Native checksum mismatch", self.run_command(build, platform, success=False))
            (lib / name).write_text(platform)
        error = self.run_command(build, "linux", "--forbid", "main.cpp", success=False)
        self.assertIn("additional identifier", error)
        self.assertFalse((out / "linux-vulkan/kova").exists())
        notices = self.root / "target/notices/linux-vulkan"
        notices.mkdir(parents=True)
        (notices / "THIRD-PARTY-NOTICES.txt").write_text("reviewed")
        (notices / "private").write_text("unrelated")
        self.run_command(build, "linux")
        binary = out / "linux-vulkan/kova"
        self.assertIn(subprocess.check_output([binary]).strip(), (b"main.cpp", b"./main.cpp"))
        notices = self.root / "target/notices/windows-vulkan"
        notices.mkdir(parents=True)
        (notices / "THIRD-PARTY-NOTICES.txt").write_text("reviewed")
        (notices / "private").write_text("unrelated")
        error = self.run_command(build, "windows", "vulkan", "--forbid", "fixture setup",
                                 success=False)
        self.assertIn("additional identifier", error)
        self.assertFalse((out / "windows-vulkan/kova-windows-x64.exe").exists())
        self.assertFalse((out / "windows-vulkan/kova-windows-x64.zip").exists())
        self.run_command(build, "windows", "vulkan")
        self.assertTrue(zipfile.is_zipfile(out / "windows-vulkan/kova-windows-x64.zip"))
        self.assertEqual((out / "windows-vulkan/kova-windows-x64.exe").read_bytes(),
                         b"MZ fixture setup")


if __name__ == "__main__":
    unittest.main()
