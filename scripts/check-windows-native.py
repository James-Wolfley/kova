"""Check the candidate's hashes and PE exports against the existing Windows runtime."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess


def exports(path):
    text = subprocess.check_output(["llvm-readobj", "--coff-exports", path], text=True)
    if "Format: COFF-x86-64" not in text:
        raise ValueError(f"Expected an x64 DLL: {path}")
    result = dict(re.findall(r"Ordinal: (\d+)\s+Name: (\S+)", text))
    if not result:
        raise ValueError(f"No exports: {path}")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("reference_lib", type=Path)
    args = parser.parse_args()
    lib = args.candidate / "lib"
    hashes = json.loads((args.candidate / "provenance.json").read_bytes())["outputs"]
    names = {p.name for p in args.reference_lib.iterdir() if p.suffix in (".lib", ".dll")}
    if not names or set(hashes) != names or {p.name for p in lib.iterdir()} != names:
        raise ValueError("Unexpected DLL or import library set")
    for name in sorted(names):
        with (lib / name).open("rb") as f:
            if hashlib.file_digest(f, "sha256").hexdigest() != hashes[name]:
                raise ValueError(f"Hash mismatch: {name}")
        if name.endswith(".dll"):
            previous = exports(args.reference_lib / name)
            current = exports(lib / name)
            if current != previous:
                raise ValueError(f"Changed exports: {name}: {sorted(previous.items() ^ current.items())[:5]}")
            print(f"{name}: {len(current)} x64 exports match by name and ordinal")


if __name__ == "__main__":
    main()
