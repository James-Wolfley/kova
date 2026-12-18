"""Offline tests. All CLI and memory probes are simulated."""

import argparse
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch
import wave


spec = importlib.util.spec_from_file_location("soak", Path(__file__).with_name("soak-voice.py"))
soak = importlib.util.module_from_spec(spec)
spec.loader.exec_module(soak)


class SoakTest(unittest.TestCase):
    def setUp(self):
        self.args = argparse.Namespace(
            binary="dummy", data=None, models=["kokoro", "orpheus"], cycles=2,
            timeout=10, skip_vram=False, ram_mib=100, vram_mib=50, recovery_seconds=0,
        )
        self.roots = []

    def render(self, cmd, **kwargs):
        root = kwargs["cwd"]
        self.roots.append(root)
        for key in ("CONFIG", "RUNTIME", "STATE"):
            self.assertEqual(Path(kwargs["env"][f"KOVA_{key}_DIR"]).parent, root)
        self.assertEqual(cmd[1:], ["tts", "batch", "--model", cmd[4], "--input", "-", "--json"])
        jobs = json.loads(kwargs["input"])
        self.assertEqual([j["text"] for j in jobs], [soak.SHORT, soak.LONG, soak.SHORT])
        files = []
        for job, duration in zip(jobs, (2, 12, 2)):
            path = Path(job["output"])
            self.assertEqual(path.parent, root)
            with wave.open(str(path), "wb") as wav:
                wav.setparams((1, 2, 24000, 0, "NONE", ""))
                wav.writeframes(b"\x00\x01" * (duration * 24000))
            files.append(dict(duration_seconds=duration, path=str(path)))
        report = dict(model=cmd[4], sample_rate=24000, files=files)
        return subprocess.CompletedProcess(cmd, 0, json.dumps(report).encode(), b"private")

    def simulate(self, render, readings):
        out = io.StringIO()
        with patch.object(soak, "memory", side_effect=readings), \
                patch.object(subprocess, "run", side_effect=render), contextlib.redirect_stdout(out):
            status = soak.run(self.args)
        self.assertNotIn("private", out.getvalue())
        for root in self.roots:
            self.assertFalse(root.exists())
            self.assertNotIn(root.name, out.getvalue())
        return status, [json.loads(line) for line in out.getvalue().splitlines()]

    def test_switches_and_cleanup(self):
        status, rows = self.simulate(self.render, [(4000, [100])] * 5)
        self.assertEqual(status, 0)
        self.assertEqual([r["model"] for r in rows], self.args.models * 2)
        self.assertEqual(len(set(self.roots)), 4)

    def test_cumulative_loss_and_second_gpu(self):
        for final in [(3899, [100, 120]), (4000, [100, 151])]:
            status, rows = self.simulate(self.render, [(4000, [100, 100]), (3950, [100, 125]), final])
            self.assertEqual(status, 1)
            self.assertEqual([r["recovered"] for r in rows], [True, False])

    def test_invalid_audio(self):
        for kind in ("truncated", "silent"):
            def damage(cmd, **kwargs):
                result = self.render(cmd, **kwargs)
                path = kwargs["cwd"] / "1.wav"
                data = path.read_bytes()
                path.write_bytes(data[:-2] if kind == "truncated" else data[:44] + bytes(len(data)-44))
                return result
            status, rows = self.simulate(damage, [(4000, [])] * 2)
            self.assertEqual(status, 1)
            self.assertEqual(rows[0]["error"], kind + "_wav")

    def test_timeout_does_not_echo_command(self):
        status, rows = self.simulate(subprocess.TimeoutExpired("private", 10), [(4000, [])] * 2)
        self.assertEqual(status, 1)
        self.assertEqual(rows[0]["error"], "timeout")

    def test_vram_unavailable_requires_explicit_skip(self):
        with patch.object(soak, "available_mib", return_value=4000), \
                patch.object(subprocess, "run") as probe:
            self.assertEqual(soak.memory(True), (4000, []))
            probe.assert_not_called()
            probe.return_value.stdout = b"100\r\n120\r\n"
            self.assertEqual(soak.memory(False), (4000, [100, 120]))
            probe.return_value.stdout = b"N/A"
            with self.assertRaisesRegex(soak.Failure, "vram_probe_failed"):
                soak.memory(False)


if __name__ == "__main__":
    unittest.main()
