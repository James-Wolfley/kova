"""Offline checks for the Windows source build's evidence gates."""

import hashlib
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch


class EvidenceTest(unittest.TestCase):
    def setUp(self):
        tmp_root = Path(__file__).resolve().parents[1] / "target"
        tmp_root.mkdir(exist_ok=True)
        tmp = tempfile.TemporaryDirectory(dir=tmp_root)
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        build = runpy.run_path(str(Path(__file__).with_name("windows-native-source.py")))
        self.verify = build["verify_compilation"]
        self.verify.__globals__["ROOT"] = root
        self.name = build["KALDI"]
        self.header = root / "mpl" / self.name / "Eigen/Core"
        self.header.parent.mkdir(parents=True)
        self.header.write_bytes(b"known")
        digest = hashlib.sha256(b"known").hexdigest()
        (root / "mpl/SHA256SUMS").write_text(f"{digest}  {self.name}/Eigen/Core\n")
        self.commands = root / "s/compile_commands.json"
        self.commands.parent.mkdir()
        self.commands.write_text(json.dumps([dict(file="test.cc", command=f"cl /MD /I{self.header.parents[1].as_posix()}")]))

    def evidence(self, header):
        with patch("subprocess.Popen") as popen:
            process = popen.return_value.__enter__.return_value
            process.returncode = 0
            process.stdout = [f"    {header}\n"]
            return self.verify("s", self.name)

    def test_header_evidence(self):
        self.assertEqual(self.evidence(self.header)["headers"], ["Eigen/Core"])
        for path in [self.header, self.header.with_name("Extra")]:
            path.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "mismatch"):
                self.evidence(self.header)
            self.header.write_bytes(b"known")

    def test_wrong_include_or_runtime(self):
        with self.assertRaisesRegex(ValueError, "Unexpected Eigen"):
            self.evidence("../other/Eigen/Core")
        self.commands.write_text(self.commands.read_text().replace("/MD", "/MT"))
        with self.assertRaisesRegex(ValueError, "runtime"):
            self.evidence(self.header)


if __name__ == "__main__":
    unittest.main()
