"""Run a trusted Kova ZIP on Windows using only its DLLs and system libraries."""

import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("sha256")
    parser.add_argument("models", nargs="+")
    parser.add_argument("--reference", action="append", default=[], help="Saved voice ID, repeat to alternate")
    parser.add_argument("--data", type=Path, default=Path(os.environ["LOCALAPPDATA"]) / "kova")
    args = parser.parse_args()
    if not (args.data / "models").is_dir():
        parser.error("--data must point to a Kova data directory containing models")
    bench = Path(__file__).resolve().parents[1] / "bench-voice.py"
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        with args.archive.open("rb") as source:
            digest = hashlib.sha256()
            for chunk in iter(lambda: source.read(1024 * 1024), b""):
                digest.update(chunk)
            if digest.hexdigest() != args.sha256.lower():
                parser.error("ZIP checksum mismatch")
            with zipfile.ZipFile(source) as archive:
                archive.extractall(root)
        env = os.environ.copy()
        env.update(KOVA_DATA_DIR=str(args.data.resolve()), KOVA_CONFIG_DIR=str(root / "config"),
                   KOVA_RUNTIME_DIR=str(root / "runtime"), KOVA_STATE_DIR=str(root / "state"),
                   PATH=str(Path(env["SYSTEMROOT"]) / "System32"))
        subprocess.run([sys.executable, str(bench), "--binary", str(root / "kova.exe"),
                        "--repeats", "1", *args.models, *(f"--reference={v}" for v in args.reference)],
                       cwd=root, env=env, check=True)


if __name__ == "__main__":
    main()
