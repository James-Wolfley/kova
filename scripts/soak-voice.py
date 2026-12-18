"""Alternate local models in fresh Kova CLI processes, without playback.

python scripts/soak-voice.py --binary ./kova.exe kokoro orpheus maya1_q8

Run on an idle machine. Deltas measure system-wide available RAM lost and
NVIDIA VRAM gained per device since startup, after each process exits.
Use --skip-vram on hosts without nvidia-smi. Output is JSON Lines.
"""

import argparse
import array
import ctypes
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import wave


OPTIONS = {
    "kokoro": {"voice": "af_heart"},
    "orpheus": {"voice": "tara"},
    "maya1_q8": {"description": "Warm, clear American female voice."},
}
SHORT = "The morning train has just arrived at the station."
LONG = (
    "The train followed the river through the valley before turning east toward "
    "the mountains. From the window we could see a narrow path along the bank "
    "and a row of small boats tied to the wooden dock. As we crossed the bridge, "
    "the clouds began to lift. Sunlight reached the fields below us and caught "
    "the silver roof of a distant barn. By the time we reached the next station, "
    "the sky was clear enough to see snow on the highest peaks."
)


class Failure(Exception):
    """Only fixed, public error codes may appear in the report."""


def available_mib():
    if sys.platform == "win32":
        # MEMORYSTATUSEX: two DWORDs followed by seven DWORDLONGs.
        class Status(ctypes.Structure):
            _fields_ = [("length", ctypes.c_uint32), ("load", ctypes.c_uint32),
                        ("total", ctypes.c_uint64), ("available", ctypes.c_uint64),
                        ("unused", ctypes.c_uint64 * 5)]

        status = Status(ctypes.sizeof(Status))
        if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            raise Failure("ram_probe_failed")
        return status.available // (1024 * 1024)
    with open("/proc/meminfo", encoding="ascii") as info:
        for line in info:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) // 1024
    raise Failure("ram_probe_failed")


def memory(skip_vram):
    try:
        gpu = []
        if not skip_vram:
            result = subprocess.run(
                ["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
                capture_output=True, check=True, timeout=10,
            )
            gpu = [int(line) for line in result.stdout.splitlines()]
            if not gpu or min(gpu) < 0:
                raise Failure("vram_probe_failed")
    except (OSError, ValueError, subprocess.SubprocessError):
        raise Failure("vram_probe_failed") from None
    try:
        return available_mib(), gpu
    except (OSError, ValueError):
        raise Failure("ram_probe_failed") from None


def recovery(args, baseline):
    until = time.monotonic() + args.recovery_seconds
    while True:
        ram, gpu = memory(args.skip_vram)
        if len(gpu) != len(baseline[1]):
            raise Failure("gpu_count_changed")
        lost = baseline[0] - ram
        gained = [now - start for now, start in zip(gpu, baseline[1])]
        ok = lost <= args.ram_mib and all(v <= args.vram_mib for v in gained)
        if ok or time.monotonic() >= until:
            return dict(recovered=ok, ram_delta_mib=lost, vram_delta_mib=gained or None)
        time.sleep(1)


def validate(path, duration, minimum):
    if not isinstance(duration, (int, float)) or not math.isfinite(duration):
        raise Failure("invalid_duration")
    with wave.open(str(path), "rb") as wav:
        if (wav.getframerate(), wav.getsampwidth(), wav.getnchannels()) != (24000, 2, 1):
            raise Failure("invalid_format")
        frames = wav.getnframes()
        if frames < minimum * 24000 or abs(frames / 24000 - duration) > 0.001:
            raise Failure("invalid_duration")
        peak = 0
        while frames:
            count = min(frames, 24000)
            data = wav.readframes(count)
            if len(data) != count * 2:
                raise Failure("truncated_wav")
            samples = array.array("h", data)
            if sys.byteorder != "little":
                samples.byteswap()
            peak = max(peak, max(map(abs, samples)))
            frames -= count
        if peak < 100:
            raise Failure("silent_wav")
    return round(duration, 3)


def batch(args, model, root):
    env = os.environ.copy()
    for key in ("CONFIG", "STATE", "RUNTIME"):
        env[f"KOVA_{key}_DIR"] = str(root / key.lower())
    if args.data:
        env["KOVA_DATA_DIR"] = str(args.data.resolve())
    jobs = [dict(text=text, output=str(root / f"{i}.wav"), **OPTIONS[model])
            for i, text in enumerate((SHORT, LONG, SHORT))]
    try:
        result = subprocess.run(
            [args.binary, "tts", "batch", "--model", model, "--input", "-", "--json"],
            input=json.dumps(jobs).encode(), capture_output=True, timeout=args.timeout,
            env=env, cwd=root,
        )
    except subprocess.TimeoutExpired:
        raise Failure("timeout") from None
    except OSError:
        raise Failure("launch_failed") from None
    if result.returncode:
        raise Failure("cli_failed")
    try:
        report = json.loads(result.stdout.strip().splitlines()[-1])
        files = report["files"]
        if (report["model"] != model or report["sample_rate"] != 24000
                or not isinstance(files, list) or len(files) != len(jobs)):
            raise Failure("invalid_report")
        return [validate(job["output"], clip["duration_seconds"], minimum)
                for job, clip, minimum in zip(jobs, files, (1, 10, 1))]
    except (KeyError, IndexError, TypeError, ValueError, OverflowError):
        raise Failure("invalid_report") from None
    except (OSError, EOFError, wave.Error):
        raise Failure("invalid_wav") from None


def run(args):
    baseline = memory(args.skip_vram)
    for cycle in range(1, args.cycles + 1):
        for model in args.models:
            row = dict(cycle=cycle, model=model)
            start = time.monotonic()
            try:
                with tempfile.TemporaryDirectory() as tmp:
                    row["audio_seconds"] = batch(args, model, Path(tmp).resolve())
            except Failure as exc:
                row["error"] = str(exc)
            row["elapsed_seconds"] = round(time.monotonic() - start, 3)
            row.update(recovery(args, baseline))
            row["ok"] = row["recovered"] and "error" not in row
            print(json.dumps(row), flush=True)
            if not row["ok"]:
                return 1
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("models", nargs="+", choices=OPTIONS)
    parser.add_argument("--binary", default="kova")
    parser.add_argument("--data", type=Path, help="Kova data directory containing models")
    parser.add_argument("--cycles", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=900, help="seconds per batch")
    parser.add_argument("--recovery-seconds", type=int, default=30)
    parser.add_argument("--ram-mib", type=int, default=1024, help="allowed RAM loss")
    parser.add_argument("--vram-mib", type=int, default=256, help="allowed growth per GPU")
    parser.add_argument("--skip-vram", action="store_true")
    args = parser.parse_args()
    if min(args.cycles, args.timeout) < 1 or min(args.recovery_seconds, args.ram_mib, args.vram_mib) < 0:
        parser.error("invalid count, timeout or memory limit")
    binary = shutil.which(args.binary)
    if not binary:
        parser.error("Kova binary unavailable")
    args.binary = str(Path(binary).resolve())
    try:
        return run(args)
    except Failure as exc:
        print(json.dumps(dict(ok=False, error=str(exc))))
    except OSError:
        print(json.dumps(dict(ok=False, error="io_failed")))
    return 1


if __name__ == "__main__":
    sys.exit(main())
