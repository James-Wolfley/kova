"""Run with python3 scripts/test_mpl_sources.py. See docs/mpl-sources.md for full tests."""

import os
from pathlib import Path
import runpy
import subprocess
import tarfile
import tempfile
import unittest
import zipfile

mpl = runpy.run_path(str(Path(__file__).with_name("mpl-sources.py")))
inputs = os.getenv("KOVA_MPL_INPUTS")


class SourcesTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_reject_changed_or_ambiguous_lock(self):
        crate = dict(name="option-ext", version="0.2.0",
                     source="registry+https://github.com/rust-lang/crates.io-index",
                     checksum=mpl["INPUTS"]["option-ext-0.2.0.crate"][1])
        mpl["check_lock"]({"package": [crate]})
        for packages in ([], [crate, crate], [dict(crate, version="0.2.1")],
                         [dict(crate, checksum="bad")], [dict(crate, source="local")]):
            with self.assertRaises(ValueError):
                mpl["check_lock"]({"package": packages})

    def test_reject_corrupt_input_before_unpacking(self):
        (self.root / "option-ext-0.2.0.crate").write_bytes(b"broken")
        out = self.root / "out"
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            mpl["build"](out, self.root)
        self.assertEqual(list(out.iterdir()), [])

    def test_repeatable_archive(self):
        tree = self.root / "test"
        tree.mkdir()
        file = tree / "test file"
        file.write_bytes(b"hello")
        a, b = self.root / "a", self.root / "b"
        mpl["pack"](tree, a)
        (tree / "SHA256SUMS").unlink()
        os.utime(file, (100, 100))
        mpl["pack"](tree, b)
        self.assertEqual(a.read_bytes(), b.read_bytes())

    @unittest.skipUnless(inputs, "Set KOVA_MPL_INPUTS for the full offline build")
    def test_full_sources(self):
        source = Path(inputs)
        stage = mpl["build"](self.root / "out", source)
        with self.assertRaises(FileExistsError):
            mpl["build"](self.root / "out", source)
        subprocess.run(["sha256sum", "--quiet", "-c", "MPL-SHA256SUMS"], cwd=stage, check=True)
        archive = stage / f"kova-mpl-sources-{stage.name}.tar.gz"
        with tarfile.open(archive) as tar:
            tar.extractall(self.root, filter="data")
        tree = self.root / archive.name.removesuffix(".tar.gz")
        subprocess.run(["sha256sum", "--quiet", "-c", "SHA256SUMS"], cwd=tree, check=True)
        notice = (stage / "MPL-SOURCES.txt").read_bytes()
        self.assertEqual(notice, (tree / "MPL-SOURCES.txt").read_bytes())
        self.assertIn(f'{mpl["DOWNLOAD"]}/{stage.name}/docs/third-party/{archive.name}'.encode(), notice)
        self.assertTrue(notice.endswith((tree / "option-ext-0.2.0/LICENSE.txt").read_bytes()))
        for name in ("option-ext-0.2.0.crate", "kaldi-eigen.tar.gz"):
            with tarfile.open(source / name) as tar:
                for member in tar:
                    if member.isfile():
                        self.assertEqual((tree / member.name).read_bytes(), tar.extractfile(member).read(), member.name)
        for patch in mpl["PATCHES"]:
            self.assertEqual((source / patch).read_bytes(), (tree / "ort-patches" / patch).read_bytes())
        changed = set()
        with zipfile.ZipFile(source / "ort-eigen.zip") as z:
            for member in z.infolist():
                if not member.is_dir() and (tree / member.filename).read_bytes() != z.read(member):
                    changed.add(member.filename)
        self.assertEqual(changed, {f'eigen-{mpl["EIGEN"]}/Eigen/src/Core/{p}' for p in mpl["PATCHED"]})


if __name__ == "__main__":
    unittest.main()
