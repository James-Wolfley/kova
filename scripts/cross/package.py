"""Validate a Windows x64 Kova build and atomically publish its local ZIP."""

import argparse
import os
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


def runtime_files(backend, binary, dll_dir, cuda_dir):
    files = [binary / "kova.exe", *(dll_dir / name for name in RUNTIME)]
    required = imports(files[0])
    if not {"onnxruntime.dll", "sherpa-onnx-c-api.dll"} <= required:
        raise ValueError("Windows voice dependencies missing from executable")
    if ("vulkan-1.dll" in required) != (backend != "cpu"):
        raise ValueError(f"Vulkan imports do not match {backend} build")
    if any(name.startswith(CUDA) for name in required) != (backend == "cuda"):
        raise ValueError(f"CUDA imports do not match {backend} build")
    if backend == "cuda":
        if not cuda_dir:
            raise ValueError("Set CROSS_CUDA_BIN to the Windows CUDA runtime directory")
        for prefix in CUDA:
            matches = [p for p in Path(cuda_dir).iterdir()
                       if re.fullmatch(prefix + r"\d+\.dll", p.name.lower())]
            if len(matches) != 1:
                raise ValueError(f"Expected one {prefix} runtime in {cuda_dir}")
            files.extend(matches)
    for dll in files[1:]:
        required.update(imports(dll))
    missing = {name for name in required if name.startswith(CUDA)} - {
        p.name.lower() for p in files
    }
    if missing:
        raise ValueError(f"Missing imported CUDA libraries: {sorted(missing)}")
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--backend", choices=["cpu", "vulkan", "cuda"], required=True)
    for name in ("bin", "dll-dir", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    args = parser.parse_args()
    files = runtime_files(args.backend, args.bin, args.dll_dir, os.getenv("CROSS_CUDA_BIN"))
    notices = ROOT / "target/notices" / f"windows-{args.backend}" / NOTICES
    for path in (ROOT / "LICENSE", notices):
        if path == notices and not path.exists() and not path.is_symlink():
            continue
        check_text(path)
        files.append(path)
    args.out.mkdir(parents=True, exist_ok=True)
    dest = args.out / f"kova-windows-x64-{args.backend}.zip"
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
