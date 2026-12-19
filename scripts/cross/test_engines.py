"""Offline checks for the Windows package contents."""

from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

SCRIPTS = Path(__file__).resolve().parents[1]


class Engines(unittest.TestCase):
    def test_cross_zip_excludes_extra_files(self):
        main = runpy.run_path(str(SCRIPTS / "cross/package.py"))["main"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ["kova.exe", "extra.exe", "voice.wav"]:
                (root / name).write_bytes(b"fixture")
            argv = ["package.py", "--bin", tmp, "--dll-dir", tmp, "--out", tmp]
            (root / "scripts").mkdir()
            (root / "docs").mkdir()
            (root / "docs/windows.md").write_text("instructions")
            (root / "LICENSE").write_text("Kova license")
            notices = root / "target/notices/windows-vulkan/THIRD-PARTY-NOTICES.txt"
            expected = ["kova.exe", "windows.md", "LICENSE"]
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
