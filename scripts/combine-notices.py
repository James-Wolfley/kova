"""Print a reproducible notice candidate for review. See docs/third-party.md."""

import argparse
import hashlib
import io
from pathlib import Path
import subprocess
import sys
import tarfile
import tomllib
import zipfile

from notices import HERE, INDEX, PRIVACY, collect, render


# SHA-256 of sorted native-notices.py output: name NUL contents NUL per file.
GPU = "6d6e13e87562aea9816166ac6bf690fc18d0e285d4832dcf5846a4dc89f3ac45"
NATIVE = {
    "linux": GPU,
    "windows-vulkan": GPU,
    "windows-cpu": "2b5a2f6f6ca9fd5eb67e7868ee24fd56c8ce6cdc7de189757648b515f47f9e92",
    "windows-cuda": "85fda690274de67c107dda566e125e40b0ed45f98b589eebfc3425ea0d1dc1ff",
}
SUPPLEMENTS = {
    "cookie-factory-0.3.3": "d09216dc1ea5f273997667935a8d6514d80f00b89fb6954ecc3a43e0a6e360de",
    "taffy-0.15.1": "f97daf1a0124413dccf399a4e6626b4b74acd05282f80b6d64ac82225650b77a",
    "thrift-0.17.0": "c2534e065069887565f871f0648b013a7e5f4a422809faf4ae3c590b7c0bf561",
}
# Windows cross-build archives in docs/native-notices.md.
SHERPA_C = "sherpa-onnx-c-api.dll"
SHERPA_CXX = "sherpa-onnx-cxx-api.dll"
DLLS = {
    "onnxruntime.dll": "422d776ab0e3218260f7f628fcb84606aaa5c21116f720c8619a6da5e0b2e0f9",
    "onnxruntime_providers_shared.dll": "0190137dee4933261c065c5d030c3568a68c7aa43cad942b4726a07011738bc2",
    SHERPA_C: "b8671426ee248d5f4ee37b26df457a14453bb32b03d463059c01294b372233da",
    SHERPA_CXX: "3047b4d6912e420e8fcb0d07ddd8437684dba70e0a2746f18388c11cb6e2987c",
    "cublas64_13.dll": "db5a1d5a0ed0ef126e005fc7449d3584353aaeb8739a18d716fe74be1254a3da",
    "cublaslt64_13.dll": "ca478e1ea932f883ef4fc284f8f33d910079df4e77f9a2ec38d9b4387795f96f",
    "cudart64_13.dll": "16ab35d8150b6105b7e49da264d360db4ece090157ad48d226c1dc7254136008",
}
LIMIT = 16 * 1024 * 1024


def native(build, directory):
    digest = hashlib.sha256()
    result = bytearray(b"\nNative libraries\n")
    for path in sorted(directory.iterdir()):
        if path.is_symlink() or not path.is_file() or path.stat().st_size + len(result) > LIMIT:
            raise ValueError("invalid native input")
        data = path.read_bytes()
        if b"\0" in data or not data.decode().strip():
            raise ValueError("invalid native text")
        digest.update(path.name.encode() + b"\0" + data + b"\0")
        result.extend(f"\n===== {path.name} =====\n".encode())
        result.extend(data)
        result.extend(b"\n")
    if digest.hexdigest() != NATIVE[build]:
        raise ValueError("native inventory mismatch")
    return result


def combine(args):
    build = args.build
    texts = native(build, args.native)
    dlls = []
    if build != "linux":
        dlls = INDEX["runtime"](args.zip, build, DLLS)
    packages = list(INDEX["dependencies"](INDEX["metadata"](build)))
    rows = sorted(INDEX["attribution"](p) for p in packages)
    index = INDEX["render"](build, rows, dlls).encode()
    lock = tomllib.loads((HERE.parent / "Cargo.lock").read_text())
    rust, gaps = render(build, collect(packages, lock), args.supplements, SUPPLEMENTS)
    if gaps:
        raise ValueError("missing Rust notices")
    unicode_notice = b""
    if build != "windows-cpu":
        unicode_notice = (HERE.parent / "docs/llama-unicode.txt").read_bytes()
        if hashlib.sha256(unicode_notice).hexdigest() != "3ea3dfd05d0cda12005bc7eead5e370d7ed964b8330195b134f24658d7300c34":
            raise ValueError("Unicode notice mismatch")
    output = index + b"\n" + rust + b"\n" + unicode_notice + texts
    if len(output) > LIMIT:
        raise ValueError("notice size limit exceeded")
    PRIVACY["scan"](io.BytesIO(output), PRIVACY["patterns"](args))
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build", choices=NATIVE)
    parser.add_argument("--native", type=Path, required=True, help="native-notices.py output directory")
    parser.add_argument("--supplements", type=Path, default=Path("target/notice-inputs"))
    parser.add_argument("--zip", type=Path, help="matching Windows cross-build ZIP")
    parser.add_argument("--build-root", action="append", default=[])
    parser.add_argument("--forbid", action="append", default=[])
    args = parser.parse_args()
    if args.build == "linux":
        if args.zip:
            parser.error("--zip requires Windows")
    elif not args.zip or args.zip.name != f"kova-windows-x64-{args.build.removeprefix('windows-')}.zip":
        parser.error("provide the matching Windows cross-build --zip")
    try:
        output = combine(args)
    except (OSError, ValueError, KeyError, StopIteration, subprocess.CalledProcessError,
            tarfile.TarError, EOFError, zipfile.BadZipFile, RuntimeError):
        parser.error("Check native and DLL pins, Rust notices, size and privacy rules locally.")
    sys.stdout.buffer.write(output)


if __name__ == "__main__":
    main()
