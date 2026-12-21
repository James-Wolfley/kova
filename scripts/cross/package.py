"""Validate a Windows x64 Kova build and atomically publish its local ZIP and setup EXE."""

import argparse
from pathlib import Path
import re
import shutil
import struct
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
ZIP_NAME = "kova-windows-x64.zip"
EXE_NAME = "kova-windows-x64.exe"
FOOTER_MAGIC = b"KOVASET1"
# Keep in sync with scripts/cross/stub/src/main.rs.
FOOTER = struct.Struct("<8sQQ")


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


def check_stub(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Expected a regular setup stub: {path}")
    if not 0 < path.stat().st_size <= 64 * 1024**2:
        raise ValueError(f"Invalid setup stub size: {path}")
    with path.open("rb") as source:
        dos = source.read(64)
        if len(dos) != 64 or dos[:2] != b"MZ":
            raise ValueError(f"Expected Windows setup stub: {path}")
        pe_offset = int.from_bytes(dos[60:64], "little")
        source.seek(pe_offset)
        if source.read(6) != b"PE\0\0\x64\x86":
            raise ValueError(f"Expected Windows AMD64 setup stub: {path}")
        source.seek(-FOOTER.size, 2)
        if source.read(len(FOOTER_MAGIC)) == FOOTER_MAGIC:
            raise ValueError(f"Setup stub already contains an embedded package: {path}")


def append_payload(stub, archive, dest):
    stub_size = stub.stat().st_size
    archive_size = archive.stat().st_size
    if not 0 < archive_size <= 2 * 1024**3:
        raise ValueError("Oversized Windows package")
    with dest.open("wb") as output, stub.open("rb") as source, archive.open("rb") as payload:
        shutil.copyfileobj(source, output, 1024 * 1024)
        if output.tell() != stub_size:
            raise ValueError("Setup stub changed while packaging")
        shutil.copyfileobj(payload, output, 1024 * 1024)
        output.write(FOOTER.pack(FOOTER_MAGIC, stub_size, archive_size))
        output.flush()
    expected = stub_size + archive_size + FOOTER.size
    if dest.stat().st_size != expected:
        raise ValueError("Failed to write setup executable")
    with dest.open("rb") as check:
        check.seek(-FOOTER.size, 2)
        magic, offset, size = FOOTER.unpack(check.read(FOOTER.size))
    if magic != FOOTER_MAGIC or offset != stub_size or size != archive_size:
        raise ValueError("Failed setup footer verification")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path)
    parser.add_argument("--dll-dir", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--stub", type=Path, help="Built Windows setup stub to embed in the EXE")
    parser.add_argument("--zip", dest="existing_zip", type=Path,
                        help="Reuse an existing Windows package ZIP")
    args = parser.parse_args()
    if args.existing_zip is None:
        if args.bin is None or args.dll_dir is None:
            parser.error("--bin and --dll-dir are required unless --zip is given")
    elif args.bin is not None or args.dll_dir is not None:
        parser.error("--zip cannot be combined with --bin or --dll-dir")
    if args.stub is not None:
        check_stub(args.stub)

    files = None
    if args.existing_zip is not None:
        if args.existing_zip.is_symlink() or not args.existing_zip.is_file():
            raise ValueError(f"Expected a regular Windows package ZIP: {args.existing_zip}")
        if not 0 < args.existing_zip.stat().st_size <= 2 * 1024**3:
            raise ValueError("Oversized Windows package")
    else:
        files = runtime_files(args.bin, args.dll_dir)
        notices = ROOT / "target/notices/windows-vulkan" / NOTICES
        for path in (ROOT / "LICENSE", notices):
            if path == notices and not path.exists() and not path.is_symlink():
                continue
            check_text(path)
            files.append(path)

    args.out.mkdir(parents=True, exist_ok=True)
    dest_zip = args.out / ZIP_NAME
    dest_exe = args.out / EXE_NAME if args.stub is not None else None
    with tempfile.TemporaryDirectory(dir=args.out) as tmp:
        staged_zip = Path(tmp) / ZIP_NAME
        if args.existing_zip is not None:
            shutil.copyfile(args.existing_zip, staged_zip)
        else:
            with zipfile.ZipFile(staged_zip, "w", zipfile.ZIP_DEFLATED, compresslevel=3) as archive:
                for path in [*files, ROOT / "docs/windows.md"]:
                    archive.write(path, path.name)
        with zipfile.ZipFile(staged_zip) as archive:
            if bad := archive.testzip():
                raise ValueError(f"Failed ZIP integrity check: {bad}")
        staged_exe = None
        if args.stub is not None:
            staged_exe = Path(tmp) / EXE_NAME
            append_payload(args.stub, staged_zip, staged_exe)
        staged_zip.replace(dest_zip)
        if staged_exe is not None:
            staged_exe.replace(dest_exe)
    print(dest_zip)
    if dest_exe is not None:
        print(dest_exe)


if __name__ == "__main__":
    main()
