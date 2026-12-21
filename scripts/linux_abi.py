"""Check public Linux binaries against Ubuntu 22.04 symbol version limits."""

import os
from pathlib import Path
import re
import subprocess
import sys


LIMITS = {"GLIBC": (2, 35), "GLIBCXX": (3, 4, 30), "CXXABI": (1, 3, 13)}
NEED = re.compile(r"\s*(?:0x)?[\da-fA-F]+:\s+Name:\s*(\S+)\s+Flags:.*\sVersion:\s*\d+\s*")


def check_elf_version_requirements(output):
    # Version definitions describe exports. Only inspect imported versions.
    needs = output.partition("Version needs section")[2]
    names = []
    expected = 0
    for line in needs.splitlines()[1:]:
        if line and not line[0].isspace():
            break
        if count := re.search(r"\bCnt:\s*(\d+)", line):
            expected += int(count[1])
        if "Name:" in line:
            match = NEED.fullmatch(line)
            if not match:
                raise ValueError("Unreadable ELF version requirements")
            names.append(match[1])
    if len(names) != expected:
        raise ValueError("Unreadable ELF version requirements: incomplete version list")
    if not any(name.startswith("GLIBC_") for name in names):
        raise ValueError("Missing ELF version requirements for glibc")
    for name in names:
        family, _, version = name.partition("_")
        if family not in LIMITS:
            continue
        if not re.fullmatch(r"[0-9]+(?:\.[0-9]+)*", version):
            raise ValueError(f"Unreadable ELF version requirements: {name}")
        current = tuple(map(int, version.split(".")))
        limit = LIMITS[family]
        if current > limit + (0,) * max(0, len(current) - len(limit)):
            shown = ".".join(map(str, limit))
            raise ValueError(f"Linux binary requires {name}; maximum is {family}_{shown}")


def check_linux_version_requirements(binary):
    try:
        output = subprocess.check_output(
            ["readelf", "--version-info", "--wide", str(binary)],
            text=True, stderr=subprocess.DEVNULL, env={**os.environ, "LC_ALL": "C"},
        )
    except (OSError, subprocess.CalledProcessError, UnicodeDecodeError) as error:
        raise ValueError(f"Unreadable ELF version requirements: {Path(binary).name}") from error
    check_elf_version_requirements(output)


if __name__ == "__main__":
    try:
        check_linux_version_requirements(sys.argv[1])
    except ValueError as error:
        sys.exit(str(error))
