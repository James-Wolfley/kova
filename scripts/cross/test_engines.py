"""Offline checks for Windows helper packaging. Run with Python's unittest."""

import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

SCRIPTS = Path(__file__).resolve().parents[1]
INSTALLER = SCRIPTS / "install-tts-engines.py"


class Engines(unittest.TestCase):
    def test_fish_license_required_before_fetch(self):
        result = subprocess.run([sys.executable, INSTALLER, "s2"], capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn(b"LICENSE.md", result.stderr)

    def test_installer_probes_staged_executable_before_replacing(self):
        install = runpy.run_path(str(INSTALLER))["install"]
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            old = dest / "qwen-tts-server.exe"
            old.write_bytes(b"existing")

            def command(args, **kwargs):
                if args[:2] == ["cmake", "--build"]:
                    build = args[2]
                    build.mkdir()
                    (build / "tts-server.exe").write_bytes(
                        b"MZ" + bytes(58) + (64).to_bytes(4, "little") + b"PE\0\0\x64\x86"
                    )
                elif args[-1] == "--help":
                    self.assertEqual(args[0].parent.parent, dest)
                    self.assertEqual(kwargs["env"]["PATH"], str(dest / "System32"))
                    return subprocess.CompletedProcess(args, 1, help_text, b"")

            with patch.dict(install.__globals__, checkout=lambda *_: None), \
                    patch.dict("os.environ", SystemRoot=tmp), patch("subprocess.run", command):
                help_text = b"--model"
                with self.assertRaises(RuntimeError):
                    install("qwen", dest)
                self.assertEqual(old.read_bytes(), b"existing")
                help_text = b"--model --host --port --codec --device"
                install("qwen", dest)
                self.assertEqual(old.read_bytes()[:2], b"MZ")

    def test_cross_zip_has_script_only(self):
        main = runpy.run_path(str(SCRIPTS / "cross/package.py"))["main"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ["kova.exe", "s2.exe", "qwen-tts-server.exe", "voice.wav"]:
                (root / name).write_bytes(b"fixture")
            argv = ["package.py", "--backend", "cpu", "--bin", tmp, "--dll-dir", tmp, "--out", tmp]
            (root / "scripts").mkdir()
            (root / "docs").mkdir()
            (root / "scripts/install-tts-engines.py").write_text("installer")
            (root / "docs/windows.md").write_text("instructions")
            (root / "LICENSE").write_text("Kova license")
            notices = root / "target/notices/windows-cpu/THIRD-PARTY-NOTICES.txt"
            expected = ["install-tts-engines.py", "kova.exe", "windows.md", "LICENSE"]
            with patch.dict(main.__globals__, ROOT=root, runtime_files=lambda *_: [root / "kova.exe"]), \
                    patch.object(sys, "argv", argv):
                main()
                with zipfile.ZipFile(next(root.glob("*.zip"))) as archive:
                    self.assertCountEqual(archive.namelist(), expected)
                notices.parent.mkdir(parents=True)
                notices.write_text("reviewed")
                main()
                with zipfile.ZipFile(next(root.glob("*.zip"))) as archive:
                    self.assertCountEqual(archive.namelist(), [*expected, notices.name])
                    self.assertEqual(archive.read(notices.name), b"reviewed")
                notices.write_text("")
                with self.assertRaises(ValueError):
                    main()

    def test_reference_batch_alternates(self):
        run = runpy.run_path(str(SCRIPTS / "bench-voice.py"))["run"]
        with patch("subprocess.run") as cmd:
            cmd.return_value = subprocess.CompletedProcess([], 1, "", "fixture")
            for model in ["fish_s2_q4_k_m", "qwen3_base_q8"]:
                with self.assertRaisesRegex(RuntimeError, "fixture"):
                    run("kova", model, 1, Path("."), ["one", "two"])
                jobs = json.loads(cmd.call_args.kwargs["input"])
                self.assertEqual([job["voice"] for job in jobs], ["one", "two", "one"])


if __name__ == "__main__":
    unittest.main()
