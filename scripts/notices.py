"""Collect third-party texts for one manual Kova download, offline."""

import argparse
import hashlib
import io
from pathlib import Path, PurePosixPath
import re
import runpy
import subprocess
import sys
import tarfile
import tomllib

HERE = Path(__file__).resolve().parent
INDEX = runpy.run_path(str(HERE / "third-party.py"))
PRIVACY = runpy.run_path(str(HERE / "public-scan.py"))

LEGAL = re.compile(
    r"(?:^|[._-])(licen[cs]es?|unlicense|copying|copyright|notices?|authors|patents|ofl)"
    r"(?:$|[._-])", re.I)
# Identical standard terms can be referenced across packages. Never substitute
# another project's MIT/BSD copyright, or infer it from Cargo authors.
STANDARD = {
    "Apache-2.0": "62c7a1e35f56406896d7aa7ca52d0cc0d272ac022b5d2796e7d6905db8a3636a",
    "BSL-1.0": "c9bff75738922193e67fa726fa225535870d2aa1059f91452c411736284ad566",
}
RUNE_REV = "21b8b993dd96148fcda3d74081eb30c9cf01a5e6"
TRANSCRIBE_REV = INDEX["TRANSCRIBE_REV"]
TRANSCRIBE_FILES = dict(INDEX["TRANSCRIBE_FILES"])
CREDIT_VERSIONS = {
    "accesskit": "0.25.2",
    "accesskit_consumer": "0.39.3",
    "libsqlite3-sys": "0.35.0",
    "spirv": "0.4.0+sdk-1.4.341.0",
}
CREDITS = {
    "common": "cfe92323955952ecc2785d520654dc989e3a5c318582e2aebf2c1083964344fb",
    "linux": "3d574cd4388b7bda3eee4d1e2c36c259b428460bff7d3f5c82cf31f3be043e56",
    "vulkan": "3207c656d141d58bc5368fe9cfb00a0615b47ae37d79f58116f3c8da79e7e557",
    "rust-library": "c19346e7ae3222899c9ed4cd5ca575e8f5c2a6b3b5b7cb48396a8cc5f0278f1d",
}


def credits(build):
    """Include notices from source headers, compiled assets and the Rust sysroot."""
    toolchain = tomllib.loads((HERE.parent / "rust-toolchain.toml").read_text())
    if toolchain["toolchain"]["channel"] != "1.100.1":
        raise ValueError("review Rust standard library credits")
    names = ["common"]
    if build == "linux":
        names.append("linux")
    names.append("vulkan")
    names.append("rust-library")
    for name in names:
        path = HERE.parent / "docs/credits" / (name + ".txt")
        data = path.read_bytes()
        if path.is_symlink() or hashlib.sha256(data).hexdigest() != CREDITS[name]:
            raise ValueError("unexpected credit file")
        yield f"===== {name} credits ====="
        yield data.decode()


def candidate(path, declared=None):
    return (path == declared or
            (LEGAL.search(path.name) and path.suffix.lower() not in {".cmake", ".rs"}))


def crate_files(package, checksum):
    root = Path(package["manifest_path"]).parent
    slug = f"{package['name']}-{package['version']}"
    archive = root.parents[2] / "cache" / root.parent.name / (slug + ".crate")
    declared = package["license_file"]
    if declared:
        declared = PurePosixPath((root / declared).relative_to(root))
    files = {}
    with archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != checksum:
            raise ValueError("cache mismatch")
        stream.seek(0)
        with tarfile.open(fileobj=stream, mode="r:gz") as tar:
            for entry in tar:
                path = PurePosixPath(entry.name).relative_to(slug)
                if entry.isdir() or not candidate(path, declared):
                    continue
                if not entry.isreg() or path in files or ".." in path.parts:
                    raise ValueError("unexpected archive member")
                files[path] = tar.extractfile(entry).read()
    if declared and declared not in files:
        raise ValueError("missing declared license")
    return files


def rune_files(root, rev):
    def git(*args):
        return subprocess.run(["git", "-C", root, *args], capture_output=True,
                              check=True).stdout

    # Read only committed blobs, including the shared license and notices.
    files = {}
    for line in git("ls-tree", "-rz", rev).split(b"\0"):
        if not line:
            continue
        info, name = line.split(b"\t", 1)
        path = PurePosixPath(name.decode())
        if candidate(path):
            mode, kind, oid = info.decode().split()
            if kind != "blob" or mode not in {"100644", "100755"}:
                raise ValueError("unexpected Rune file")
            files[path] = git("cat-file", "blob", oid)
    if not {PurePosixPath("LICENSE"), PurePosixPath("THIRD_PARTY_NOTICES.md")} <= files.keys():
        raise ValueError("missing Rune notices")
    return files


def git_file(root, rev, path):
    def git(*args):
        return subprocess.run(["git", "-C", root, *args], capture_output=True,
                              check=True).stdout

    entries = [entry for entry in git("ls-tree", "-z", rev, "--", path).split(b"\0") if entry]
    if len(entries) != 1:
        raise ValueError("missing or duplicate repository file")
    info, name = entries[0].split(b"\t", 1)
    mode, kind, oid = info.decode().split()
    if name != path.encode() or kind != "blob" or mode not in {"100644", "100755"}:
        raise ValueError("unexpected repository file")
    return git("cat-file", "blob", oid)


def transcribe_files(root, rev):
    if rev != TRANSCRIBE_REV:
        raise ValueError("review transcribe.cpp revision")
    files = {}
    for path, expected in TRANSCRIBE_FILES.items():
        data = git_file(root, rev, path)
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError("Unexpected transcribe.cpp notice")
        files[PurePosixPath(path)] = data
    return files


def repository_root(directory):
    for path in (directory, *directory.parents):
        if (path / ".git").exists():
            return path
    raise ValueError("missing repository root")


def collect(packages, lock):
    checksums = {(p["name"], p["version"]): p["checksum"] for p in lock["package"]
                 if p.get("source") == INDEX["REGISTRY"]}
    rune = {}
    for p in sorted(packages, key=lambda p: (p["name"], p["version"], p["source"] or "")):
        INDEX["attribution"](p)  # Apply the index's public field and source allowlist.
        name, version = p["name"], p["version"]
        if p["source"] == INDEX["REGISTRY"]:
            if name in CREDIT_VERSIONS and version != CREDIT_VERSIONS[name]:
                raise ValueError("review embedded credits after dependency change")
            url = f"https://crates.io/api/v1/crates/{name}/{version}/download"
            files = crate_files(p, checksums[name, version])
        elif p["source"] == INDEX["TRANSCRIBE_SOURCE"]:
            rev = p["source"].split("#")[1]
            if rev != TRANSCRIBE_REV:
                raise ValueError("review transcribe.cpp revision")
            directory = Path(p["manifest_path"]).parent
            root = repository_root(directory)
            subdir = PurePosixPath(directory.relative_to(root))
            url = f"{INDEX['TRANSCRIBE']}/tree/{rev}" + (f"/{subdir}" if subdir.parts else "")
            files = transcribe_files(root, rev)
        else:
            rev = p["source"].split("#")[1]
            if rev != RUNE_REV:
                raise ValueError("review Rune asset and adapter credits")
            directory = Path(p["manifest_path"]).parent
            root = repository_root(directory)
            subdir = PurePosixPath(directory.relative_to(root))
            url = f"{INDEX['RUNE']}/tree/{rev}/{subdir}"
            if rev not in rune:
                rune[rev] = rune_files(root, rev)
            files = {path.relative_to(subdir): text for path, text in rune[rev].items()
                     if path.is_relative_to(subdir)}
            if subdir.parts[0] in {"crates", "themes"}:
                for filename in ("LICENSE", "THIRD_PARTY_NOTICES.md"):
                    files[PurePosixPath("Rune", filename)] = rune[rev][PurePosixPath(filename)]
        yield name, version, p["license"], url, files


def render(build, records, supplements=None, pins=None):
    records = list(records)
    if not records:
        raise ValueError("empty dependency set")
    shared = {hashlib.sha256(data).hexdigest(): data
              for *_, files in records for data in files.values()}
    texts = {}
    rows = [f"Kova third-party notices: {build}", "Cargo dependencies including build tools."]
    gaps = []
    for name, version, license_id, url, files in records:
        slug = f"{name}-{version}"
        rows.extend(["", f"{name} {version} | {license_id or 'See license file'}",
                     f"Source: {url}"])
        if "MPL-" in (license_id or ""):
            rows.append("MPL covered source is available at the source URL above.")
        # Skip short SPDX pointers and nested vendor licenses as evidence of
        # the parent package's terms. Still include their original bytes.
        primary = any((len(path.parts) == 1 or path.parts[0] == "Rune")
                      and re.match(r"(?:un)?licen[cs]e|copying", path.name, re.I)
                      and len(data) >= 500 for path, data in files.items())
        if not primary:
            for term, digest in STANDARD.items():
                if term in re.split(r" OR |/", license_id or "") and digest in shared:
                    files[PurePosixPath("Standard", term)] = shared[digest]
                    primary = True
                    break
        extra = supplements / (slug + ".txt") if supplements else None
        if extra and extra.exists():
            if extra.is_symlink() or not extra.is_file():
                raise ValueError("invalid supplement")
            data = extra.read_bytes()
            if pins is not None and pins.get(slug) != hashlib.sha256(data).hexdigest():
                raise ValueError("unexpected supplement")
            files[PurePosixPath("Supplement")] = data
        elif not primary or (name == "thrift" and not any(
                path.stem.upper() == "NOTICE" for path in files)):
            gaps.append(slug)
        for path, data in sorted(files.items()):
            if not data.strip() or b"\0" in data or not re.fullmatch(r"[\w./+ -]+", str(path)):
                raise ValueError("invalid notice")
            number = texts.setdefault(data, len(texts) + 1)
            rows.append(f"  [{number}] {path}")
    if gaps:
        rows.insert(0, "DRAFT: missing notices for " + ", ".join(gaps))
    for data, number in texts.items():
        rows.extend(["", f"===== [{number}] =====", data.decode("utf-8")])
    rows.extend(credits(build))
    return ("\n".join(rows) + "\n").encode(), gaps


def generate(args):
    packages = INDEX["dependencies"](INDEX["metadata"](args.build))
    lock = tomllib.loads((HERE.parent / "Cargo.lock").read_text())
    output, gaps = render(args.build, collect(packages, lock), args.supplements)
    try:
        PRIVACY["scan"](io.BytesIO(output), PRIVACY["patterns"](args))
    except ValueError:
        print("Release privacy check failed. No notices written.", file=sys.stderr)
        return 1
    if gaps:
        print("Missing license or NOTICE: " + ", ".join(gaps), file=sys.stderr)
        if not args.draft:
            return 1
    sys.stdout.buffer.write(output)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build", choices=INDEX["FEATURES"])
    parser.add_argument("--draft", action="store_true", help="allow marked incomplete output")
    parser.add_argument("--supplements", type=Path, help="directory of reviewed name-version.txt files")
    parser.add_argument("--build-root", action="append", default=[])
    parser.add_argument("--forbid", action="append", default=[])
    try:
        return generate(parser.parse_args())
    except (OSError, ValueError, KeyError, StopIteration, subprocess.CalledProcessError,
            tarfile.TarError, EOFError):
        parser.error("Check the locked Cargo cache, notice files and release privacy rules locally.")


if __name__ == "__main__":
    sys.exit(main())
