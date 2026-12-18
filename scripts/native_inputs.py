"""Validate the reviewed native library inventory before an isolated build."""

import hashlib
from pathlib import Path
import re
import shutil
import sys


LINUX = {f"lib{name}.a" for name in (
    "sherpa-onnx-c-api", "sherpa-onnx-core", "kaldi-hmm-gmm-core", "kaldi-native-io-core",
    "kaldi-decoder-core", "sherpa-onnx-kaldifst-core", "sherpa-onnx-fstfar", "sherpa-onnx-fst",
    "kaldi-native-fbank-core", "kissfft-float", "onnxruntime", "ssentencepiece_core", "utf8proc",
)}
WINDOWS = {f"{name}.{ext}" for name in ("onnxruntime", "sherpa-onnx-c-api", "sherpa-onnx-cxx-api")
           for ext in ("dll", "lib")} | {"onnxruntime_providers_shared.dll"}


def inventory(platform, path):
    expected = {"linux": LINUX, "windows": WINDOWS}[platform]
    pins = {}
    for line in path.read_text(encoding="ascii").splitlines():
        digest, sep, name = line.partition("  ")
        if not sep or name not in expected or name in pins or not re.fullmatch("[0-9a-f]{64}", digest):
            raise ValueError("Malformed or unexpected native checksum entry")
        pins[name] = digest
    if pins.keys() != expected:
        raise ValueError("Incomplete native library inventory")
    return pins


def stage(platform, source, dest):
    pins = inventory(platform, source / "SHA256SUMS")
    dest.mkdir()
    for name, digest in pins.items():
        src = source / "lib" / name
        if src.is_symlink() or not src.is_file() or not src.stat().st_size:
            raise ValueError(f"Invalid native input: {name}")
        shutil.copyfile(src, dest / name)
        with (dest / name).open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
                raise ValueError(f"Native checksum mismatch: {name}")


if __name__ == "__main__":
    stage(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
