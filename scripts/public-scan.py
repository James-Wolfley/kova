#!/usr/bin/env python3
"""Reject private strings in release binaries and Windows ZIP contents."""

import argparse
import os
from pathlib import Path
import pwd
import socket
import sys
import zipfile


def forbidden(args):
    account = pwd.getpwuid(os.getuid())
    paths = {"/home/", "/Users/", "/root/", account.pw_dir, str(Path.home()),
             str(Path(__file__).resolve().parents[1]), str(Path.cwd()), *args.build_root}
    paths.update(str(Path(p).resolve()) for p in args.build_root)
    for value in paths - {"/"}:
        yield "private path", value
        yield "private path", value.replace("/", "\\")
        yield "private path", value.replace("/", "\\\\")
    for name in (account.pw_name, os.getenv("USER"), os.getenv("LOGNAME")):
        if name and name != "root":
            yield "login", name
    hostname = socket.gethostname()
    if hostname not in ("localhost", "localhost.localdomain"):
        yield "hostname", hostname
    for value in args.forbid:
        yield "additional identifier", value


def patterns(args):
    needles = {}
    for kind, value in forbidden(args):
        if not value:
            raise ValueError("empty forbidden identifier")
        for variant in {value, value.lower(), value.upper()}:
            for encoding in ("utf-8", "utf-16le", "utf-16be"):
                needles[variant.encode(encoding).lower()] = kind
    return needles


def scan(stream, needles):
    overlap = max(map(len, needles)) - 1
    tail = b""
    offset = 0
    while chunk := stream.read(2**20):
        data = tail + chunk.lower()
        for needle, kind in needles.items():
            at = data.find(needle)
            if at >= 0:
                raise ValueError(f"{kind} at byte {offset - len(tail) + at}")
        tail = data[-overlap:]
        offset += len(chunk)
    if not offset:
        raise ValueError("empty artifact")


def check(path, needles):
    if not path.is_file() or path.is_symlink():
        raise ValueError("expected a regular artifact")
    with path.open("rb") as stream:
        scan(stream, needles)
    if path.suffix.lower() == ".zip" or zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as archive:
            if not archive.infolist():
                raise ValueError("empty ZIP")
            for index, entry in enumerate(archive.infolist()):
                if entry.is_dir():
                    continue
                with archive.open(entry) as stream:
                    try:
                        scan(stream, needles)
                    except ValueError as error:
                        raise ValueError(f"ZIP member {index}: {error}") from error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-root", action="append", default=[])
    parser.add_argument("--forbid", action="append", default=[])
    parser.add_argument("artifacts", nargs="+", type=Path)
    args = parser.parse_args()
    try:
        needles = patterns(args)
        for path in args.artifacts:
            check(path, needles)
    except (OSError, ValueError, zipfile.BadZipFile, RuntimeError) as error:
        sys.exit(f"Release privacy check failed: {error}")


if __name__ == "__main__":
    main()
