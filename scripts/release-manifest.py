"""Write a signed Kova update envelope to stdout. No network or publishing."""

import argparse
import subprocess
import sys
from pathlib import Path

sys.dont_write_bytecode = True
from release import PIN, ROOT, check_metadata, digest, linux_version, public_key, sign


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--key", type=Path, required=True, help="Ed25519 private key PEM")
    parser.add_argument("--binary", type=Path, required=True, help="Trusted local release build")
    parser.add_argument("--backend", choices=("vulkan", "cpu", "cuda"), default="vulkan",
                        help="Linux edition for this private feed")
    parser.add_argument("--url", required=True, help="Final HTTPS URL of the raw binary")
    parser.add_argument("--days", type=int, default=30, help="Metadata validity in days")
    args = parser.parse_args()
    try:
        check_metadata(args.url, args.days)
        if public_key(args.key) == (ROOT / PIN).read_text().strip():
            raise ValueError("Use scripts/release.py for the production key")
        binary = args.binary.resolve(strict=True)
        sha = digest(binary)
        target, version = linux_version(binary)
        if args.backend != "vulkan":
            target += f"-{args.backend}"
        print(sign(args.key, target, version, binary.stat().st_size, sha, args.url, args.days))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
