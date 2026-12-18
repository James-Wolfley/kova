"""Offline checks for Linux speech build provenance."""

import hashlib
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest import mock


def load():
    script = Path(__file__).with_name("linux-speech.py")
    spec = importlib.util.spec_from_file_location("speech", script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Speech(unittest.TestCase):
    def setUp(self):
        self.s = load()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.s.WORK = self.s.CACHE = Path(tmp.name)
        self.tree = self.s.WORK / "tree"
        self.header = self.tree / "Eigen/Core"
        self.header.parent.mkdir(parents=True)
        self.header.write_bytes(b"test")

    def test_corrupt_cache(self):
        with self.assertRaisesRegex(ValueError, "Unexpected digest"):
            self.s.fetch("tree/Eigen/Core", "unused", "0" * 64)

    def test_tree_change(self):
        expected = hashlib.sha256(self.s.manifest(self.tree)).hexdigest()
        self.s.EIGEN_TREES = {self.tree: expected}
        self.s.verify_eigen()
        (self.tree / "Eigen/Extra").write_bytes(b"test")
        with self.assertRaisesRegex(ValueError, "Unexpected Eigen tree"):
            self.s.verify_eigen()

    def test_compiler_inputs(self):
        build = self.s.WORK / "build"
        build.mkdir()
        for header, expected in [(self.header, None), ("/usr/include/eigen3/Eigen/Core", "Unexpected"),
                                 ("/usr/include/stdio.h", "No Eigen")]:
            def deps(*args, stdout, **kwargs):
                stdout.write(f"test.o: #deps 1\n    {header}\n".encode())

            with mock.patch.object(self.s.subprocess, "run", side_effect=deps):
                if expected:
                    with self.assertRaisesRegex(ValueError, expected):
                        self.s.check_headers("build", self.tree)
                else:
                    self.s.check_headers("build", self.tree)
                    self.assertEqual((build / "included-eigen.sha256").read_bytes(),
                                     self.s.manifest(self.tree))


if __name__ == "__main__":
    unittest.main()
