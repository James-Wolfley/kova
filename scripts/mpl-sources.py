"""Build a local, versioned MPL source candidate. See docs/mpl-sources.md."""

import argparse
import gzip
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
ORT = "33ca9628233dc8f002435e868d4c2e9f82766ca1"
EIGEN = "1d8b82b0740839c0de7f1242a3585e3390ff5f33"
RAW = f"https://raw.githubusercontent.com/microsoft/onnxruntime/{ORT}"
DOWNLOAD = "https://raw.githubusercontent.com/James-Wolfley/kova/refs/tags"
PATCHES = ("s390x-build.patch", "s390x-build-werror.patch")
INPUTS = {
    "option-ext-0.2.0.crate": (
        "https://static.crates.io/crates/option-ext/option-ext-0.2.0.crate",
        "04744f49eae99ab78e0d5c0b603ab218f515ea8cfe5a456d7629ad883a3b6e7d"),
    "kaldi-eigen.tar.gz": (
        "https://gitlab.com/libeigen/eigen/-/archive/5.0.1/eigen-5.0.1.tar.gz",
        "e9c326dc8c05cd1e044c71f30f1b2e34a6161a3b6ecf445d56b53ff1669e3dec"),
    "ort-eigen.zip": (
        f"https://github.com/eigen-mirror/eigen/archive/{EIGEN}/eigen-{EIGEN}.zip",
        "6a60d76351f97132669daeeb721d6bf14b008101883ad2d687a3201c5c461eb0"),
    PATCHES[0]: (
        f"{RAW}/cmake/patches/eigen/{PATCHES[0]}",
        "6d41f4504f665bc591336c668a1aa16ffc5e0f02fe9c2f9c46c6f5660b54c849"),
    PATCHES[1]: (
        f"{RAW}/cmake/patches/eigen/{PATCHES[1]}",
        "a1a7b0ca8382cb00542587b6bc725f59abd59ad5bb491825f7876ad6e344ef0b"),
    "ort-LICENSE": (
        f"{RAW}/LICENSE",
        "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c"),
}
PATCHED = {
    "RandomImpl.h": "4457a9ace6ff2ac291b8d3986fc33f44df0625bd75f515fe7acf21cddf18e537",
    "arch/ZVector/Complex.h": "8e9921cf76e23ba38975cf9c88e1396f81270ec063eb58326cb1f6b20204f804",
    "arch/ZVector/MathFunctions.h": "4a2f9b0763cbac50962399e9c2293ddb73c7a4090276b72bb3e46010cedd7882",
    "arch/ZVector/PacketMath.h": "71d988350401dbff8cf3f7d0d39ed11f793c7279b41696bdf4401f4a26bdad5c",
}


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def check_lock(lock):
    crates = [p for p in lock["package"] if p["name"] == "option-ext"]
    if (len(crates) != 1 or crates[0]["version"] != "0.2.0"
            or crates[0].get("checksum") != INPUTS["option-ext-0.2.0.crate"][1]
            or crates[0].get("source") != "registry+https://github.com/rust-lang/crates.io-index"):
        raise ValueError("Review option-ext source pins against Cargo.lock")


def collect(work, inputs):
    for name, (url, expected) in INPUTS.items():
        path = work / name
        if inputs is None:
            subprocess.run(["curl", "-q", "-fsSL", "--proto", "=https", "--retry", "2",
                            "--max-time", "180", "-o", path, url], check=True)
        else:
            shutil.copyfile(inputs / name, path)
        if digest(path) != expected:
            raise ValueError(f"SHA-256 mismatch: {name}")


def unpack(work, tree):
    for name in ("option-ext-0.2.0.crate", "kaldi-eigen.tar.gz"):
        with tarfile.open(work / name) as archive:
            archive.extractall(tree, filter="data")
    with zipfile.ZipFile(work / "ort-eigen.zip") as archive:
        archive.extractall(tree)
    ort = tree / f"eigen-{EIGEN}"
    patches = tree / "ort-patches"
    patches.mkdir()
    shutil.copyfile(work / "ort-LICENSE", patches / "LICENSE")
    for name in PATCHES:
        shutil.copyfile(work / name, patches / name)
        subprocess.run(["patch", "--binary", "--ignore-whitespace", "-p1", "--batch",
                        "--forward", "--fuzz=0", "--no-backup-if-mismatch", "-i", patches / name],
                       cwd=ort, check=True)
    for name, expected in PATCHED.items():
        if digest(ort / "Eigen/src/Core" / name) != expected:
            raise ValueError(f"Unexpected patched Eigen header: {name}")
    license_text = (tree / "option-ext-0.2.0/LICENSE.txt").read_bytes()
    for eigen in (tree / "eigen-5.0.1", ort):
        if (eigen / "COPYING.MPL2").read_bytes() != license_text:
            raise ValueError(f"Review MPL license in {eigen}")
    return license_text


def notice(tag, archive):
    sources = "\n".join(f"{name}\n{url}\nSHA-256: {sha}" for name, (url, sha) in INPUTS.items())
    return f"""Kova {tag} | Mozilla Public License 2.0 source access

Download the covered source, including changes, free of charge:
{DOWNLOAD}/{tag}/docs/third-party/{archive}

The MPL-covered files are available under the Mozilla Public License 2.0.
The license follows below and is also at https://www.mozilla.org/MPL/2.0/
See individual files and Eigen's COPYING.* files for other terms.

option-ext-0.2.0/ contains the published Rust crate.
eigen-5.0.1/ contains Kaldi's Eigen source.
eigen-{EIGEN}/ contains ONNX Runtime's Eigen source
with both patches in ort-patches/ already applied in the order below.
The patch directory includes the ONNX Runtime license.
Recipe: https://github.com/microsoft/onnxruntime/blob/{ORT}/cmake/external/eigen.cmake

Source inputs
{sources}

"""


def pack(tree, archive):
    files = sorted(p for p in tree.rglob("*") if p.is_file())
    manifest = tree / "SHA256SUMS"
    manifest.write_text("".join(f"{digest(p)}  {p.relative_to(tree)}\n" for p in files))
    with archive.open("wb") as out, gzip.GzipFile(filename="", mode="wb", fileobj=out, mtime=0) as gz:
        with tarfile.open(mode="w|", fileobj=gz) as tar:
            for path in [*files, manifest]:
                info = tarfile.TarInfo(f"{tree.name}/{path.relative_to(tree)}")
                info.size = path.stat().st_size
                info.mode = 0o755 if path.stat().st_mode & 0o100 else 0o644
                with path.open("rb") as src:
                    tar.addfile(info, src)


def build(output, inputs=None):
    check_lock(tomllib.loads((ROOT / "Cargo.lock").read_text()))
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}(?:-(?:alpha|beta|dev|rc)\.(?:0|[1-9][0-9]*))?", version):
        raise ValueError("Expected a Kova workspace release version")
    tag = f"v{version}"
    dest = output / tag
    if dest.exists():
        raise FileExistsError(dest)
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.resolve()) as tmp:
        work = Path(tmp)
        collect(work, inputs)
        tree = work / f"kova-mpl-sources-{tag}"
        tree.mkdir()
        license_text = unpack(work, tree)
        stage = work / "stage"
        stage.mkdir()
        archive = stage / f"{tree.name}.tar.gz"
        text = stage / "MPL-SOURCES.txt"
        text.write_bytes(notice(tag, archive.name).encode() + license_text)
        shutil.copyfile(text, tree / text.name)
        pack(tree, archive)
        (stage / "MPL-SHA256SUMS").write_text(f"{digest(archive)}  {archive.name}\n{digest(text)}  {text.name}\n")
        stage.rename(dest)
    return dest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "target/mpl-sources",
                        help="Parent of a new vX.Y.Z directory")
    parser.add_argument("--inputs", type=Path, help="Use these local inputs only, without downloads")
    args = parser.parse_args()
    print("Source candidate, verify against actual builds before publishing:", build(args.output, args.inputs))
