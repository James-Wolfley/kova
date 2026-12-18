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


# Public CI directory in the upstream static library and two adjacent
# accessibility bus object names. Only exempt the generic path marker.
PUBLIC = {
    b"/home/": (b"", b"/home/runner/work/sherpa-onnx/sherpa-onnx/"),
    b"/root/": (b"/org/a11y/atspi/accessible", b"/root/org/a11y/atspi/accessible/"),
}


def scan(stream, needles):
    behind = max(len(left) for left, _ in PUBLIC.values())
    ahead = max(max(map(len, needles)), max(len(right) for _, right in PUBLIC.values()))
    tail = b""
    offset = 0
    start = 0
    while True:
        chunk = stream.read(2**20)
        data = tail + chunk.lower()
        end = max(start, len(data) - ahead) if chunk else len(data)
        for needle, kind in needles.items():
            at = data.find(needle, start)
            while 0 <= at < end:
                if kind == "private path" and needle in PUBLIC:
                    left, right = PUBLIC[needle]
                    if data.endswith(left, 0, at) and data.startswith(right, at):
                        at = data.find(needle, at + 1)
                        continue
                raise ValueError(f"{kind} at byte {offset - len(tail) + at}")
        if not chunk:
            break
        start = min(end, behind)
        tail = data[end - start:]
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
