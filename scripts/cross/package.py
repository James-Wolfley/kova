"""Validate a Windows x64 Kova build and atomically publish its local ZIP."""

import argparse
from pathlib import Path
import re
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[2]
RUNTIME = (
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
    "sherpa-onnx-c-api.dll",
    "sherpa-onnx-cxx-api.dll",
)
CUDA = ("cudart64_", "cublas64_", "cublaslt64_")
NOTICES = "THIRD-PARTY-NOTICES.txt"
TEXT_LIMITS = {"LICENSE": 64 * 1024, NOTICES: 16 * 1024**2}


def check_text(path):
    if (path.is_symlink() or not path.is_file()
            or not 0 < path.stat().st_size <= TEXT_LIMITS[path.name]):
        raise ValueError(f"Invalid notice file or size: {path.name}")
    text = path.read_text(encoding="utf-8-sig")
    if not text.strip() or "\0" in text:
        raise ValueError(f"Expected nonempty UTF-8 text: {path.name}")


def imports(path):
    headers = subprocess.check_output(
        ["llvm-readobj", "--file-headers", "--coff-imports", path], text=True
    )
    if "Machine: IMAGE_FILE_MACHINE_AMD64" not in headers:
        raise ValueError(f"Expected Windows AMD64: {path}")
    if path.name == "kova.exe" and "SizeOfStackReserve: 8388608\n" not in headers:
        raise ValueError("Kova UI requires an 8 MiB stack reservation")
    return set(re.findall(r"^\s*name: (\S+\.dll)$", headers.lower(), re.M))


def runtime_files(binary, dll_dir):
    files = [binary / "kova.exe", *(dll_dir / name for name in RUNTIME)]
    required = imports(files[0])
    if not {"onnxruntime.dll", "sherpa-onnx-c-api.dll"} <= required:
        raise ValueError("Windows voice dependencies missing from executable")
    if "vulkan-1.dll" not in required:
        raise ValueError("Vulkan imports missing")
    for dll in files[1:]:
        required.update(imports(dll))
    if any(name.startswith(CUDA) for name in required):
        raise ValueError("Unexpected CUDA imports")
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bin", "dll-dir", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    args = parser.parse_args()
    files = runtime_files(args.bin, args.dll_dir)
    notices = ROOT / "target/notices/windows-vulkan" / NOTICES
    for path in (ROOT / "LICENSE", notices):
        if path == notices and not path.exists() and not path.is_symlink():
            continue
        check_text(path)
        files.append(path)
    args.out.mkdir(parents=True, exist_ok=True)
    dest = args.out / "kova-windows-x64-vulkan.zip"
    with tempfile.TemporaryDirectory(dir=args.out) as tmp:
        staged = Path(tmp) / dest.name
        with zipfile.ZipFile(staged, "w", zipfile.ZIP_DEFLATED, compresslevel=3) as archive:
            for path in [*files, ROOT / "docs/windows.md", ROOT / "scripts/install-tts-engines.py"]:
                archive.write(path, path.name)
        with zipfile.ZipFile(staged) as archive:
            if bad := archive.testzip():
                raise ValueError(f"Failed ZIP integrity check: {bad}")
        staged.replace(dest)
    print(dest)


if __name__ == "__main__":
    main()
