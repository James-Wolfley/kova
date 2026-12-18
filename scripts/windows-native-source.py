"""Run inside a dedicated KovaTest subdirectory with the existing x64 toolchain."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile

ROOT = Path(__file__).resolve().parent
ORT = "33ca9628233dc8f002435e868d4c2e9f82766ca1"
SHERPA = "52a0e1e979f752ffdcb383851a8c70614cb48486"
EIGEN = "eigen-1d8b82b0740839c0de7f1242a3585e3390ff5f33"
KALDI = "eigen-5.0.1"


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def run(log, *cmd):
    args = list(map(str, cmd))
    print(subprocess.list2cmdline(args), flush=True)
    with open(log, "a", encoding="utf8") as out:
        print(subprocess.list2cmdline(args), file=out, flush=True)
        result = subprocess.run(args, stdout=out, stderr=subprocess.STDOUT)
    if result.returncode:
        print(Path(log).read_bytes()[-3500:].decode(errors="replace"))
        raise SystemExit(result.returncode)


def prepare(name, expected, url=None):
    archive = ROOT / (name + ".tgz")
    if not archive.exists() and url:
        run("fetch.log", "curl.exe", "-q", "-fsSL", "--proto", "=https", "-o", archive, url)
    if sha(archive) != expected:
        raise ValueError(f"Wrong hash for {archive}")
    dest = ROOT / name
    if not dest.exists():
        tmp = ROOT / (name + "-extract")
        tmp.mkdir(exist_ok=True)
        with tarfile.open(archive) as tar:
            tar.extractall("\\\\?\\" + str(tmp), members=(m for m in tar if m.isfile()), filter="data")
        [folder] = tmp.iterdir()
        folder.rename(dest)
    return dest


def verify(folder, name):
    prefix = name + "/"
    expected = {}
    for line in (ROOT / "mpl/SHA256SUMS").read_text(encoding="utf8").splitlines():
        digest, file = line.split("  ", 1)
        if file.startswith(prefix):
            expected[file[len(prefix):]] = digest
    actual = {p.relative_to(folder).as_posix(): sha(p) for p in folder.rglob("*") if p.is_file()}
    if not expected or actual != expected:
        raise ValueError(f"{name} mismatch: {sorted(set(expected.items()) ^ set(actual.items()))[:5]}")
    print(f"{folder}: matched {len(actual)} files", flush=True)
    return len(actual)


def verify_compilation(build, name):
    """Use Ninja's MSVC /showIncludes records to check actual header inputs."""
    folder = ROOT / build
    commands = json.loads((folder / "compile_commands.json").read_bytes())
    eigen = ROOT / "mpl" / name
    count = 0
    for entry in commands:
        if Path(entry["file"]).suffix.lower() not in (".c", ".cc", ".cpp", ".cxx"):
            continue
        command = entry["command"].replace("\\", "/").lower()
        if eigen.as_posix().lower() in command:
            if not re.search(r" [/-]md ", command) or re.search(r" [/-]mt[d]? ", command):
                raise ValueError(f"Review runtime for {entry['file']}")
            count += 1
    headers = set()
    with subprocess.Popen(["ninja", "-C", build, "-t", "deps"], stdout=subprocess.PIPE,
                          text=True, errors="replace") as ninja:
        for line in ninja.stdout:
            if "/eigen/" in line.replace("\\", "/").lower():
                header = (folder / line.strip()).resolve()
                if not header.is_relative_to(eigen):
                    raise ValueError(f"Unexpected Eigen include: {header}")
                headers.add(header.relative_to(eigen).as_posix())
    if ninja.returncode or not count or "Eigen/Core" not in headers:
        raise ValueError(f"No verified Eigen compilation for {build}")
    return {"files": verify(eigen, name), "md_commands_with_include": count, "headers": sorted(headers)}


def smoke(lib):
    (lib.parent / "check.cc").write_text(r"""
#include <iostream>
#include "onnxruntime_c_api.h"
#include "sherpa-onnx/c-api/cxx-api.h"
int main() {
  auto ort = OrtGetApiBase();
  if (!ort || !ort->GetApi(ORT_API_VERSION)) return 1;
  std::cout << ort->GetVersionString() << " " << SherpaOnnxGetVersionStr()
            << " " << sherpa_onnx::cxx::GetGitSha1() << std::endl;
  return std::string(ort->GetVersionString()) != "1.28.2" ||
         std::string(SherpaOnnxGetVersionStr()) != "2.0.3" ||
         sherpa_onnx::cxx::GetGitSha1() != "52a0e1e9";
}
""")
    run("check.log", "cl", "/MD", "/EHsc", "/std:c++17", "/Isherpa",
        "/Iort/include/onnxruntime/core/session", "candidate/check.cc", "/Focandidate/check.obj",
        "/Fecandidate/lib/check.exe", "/link", "/LIBPATH:candidate/lib",
        "onnxruntime.lib", "sherpa-onnx-c-api.lib", "sherpa-onnx-cxx-api.lib")
    run("check.log", lib / "check.exe")
    (lib / "check.exe").replace(lib.parent / "check.exe")


def environment():
    if ROOT.parent != Path(os.environ["LOCALAPPDATA"]) / "KovaTest":
        raise ValueError("Copy this script to a new directory immediately below KovaTest")
    os.chdir(ROOT)
    tmp = ROOT / "tmp"
    tmp.mkdir(exist_ok=True)
    os.environ.update(TEMP=str(tmp), TMP=str(tmp), CMAKE_BUILD_PARALLEL_LEVEL="4",
                      PYTHONDONTWRITEBYTECODE="1", GIT_CONFIG_NOSYSTEM="1",
                      GIT_CONFIG_GLOBAL="NUL", GIT_TERMINAL_PROMPT="0", VSCMD_SKIP_SENDTELEMETRY="1")
    dev = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/2022/BuildTools/Common7/Tools/VsDevCmd.bat"
    env = subprocess.check_output(f'call "{dev}" -arch=x64 -host_arch=x64 >nul && set', shell=True, text=True)
    for line in env.splitlines():
        key, _, value = line.partition("=")
        if key:
            os.environ[key] = value
    os.environ["PATH"] = f"{ROOT.parent / 'build/git/cmd'};{Path(sys.executable).parent};" + os.environ["PATH"]
    for tool in ("cmake", "ninja", "git", "cl"):
        run("tools.log", tool, "/?" if tool == "cl" else "--version")


def configure(name, src, *flags):
    # MSVC embeds absolute __FILE__ paths in diagnostic strings even in Release.
    release = f"/O2 /Ob2 /DNDEBUG /experimental:deterministic /pathmap:{ROOT.as_posix()}=C:/src"
    run(name + ".log", "cmake", "-G", "Ninja", "-S", src, "-B", name,
        "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL",
        "-DCMAKE_C_FLAGS_RELEASE=" + release, "-DCMAKE_CXX_FLAGS_RELEASE=" + release,
        "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON", "-DCMAKE_TLS_VERIFY=ON",
        "-DCMAKE_EXPORT_NO_PACKAGE_REGISTRY=ON", "-DCMAKE_FIND_USE_PACKAGE_REGISTRY=OFF",
        "-DCMAKE_INSTALL_PREFIX=" + (ROOT / "install").as_posix(),
        "-DPython_EXECUTABLE=" + Path(sys.executable).as_posix(), *flags)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--mpl-sha256", required=True)
    args = parser.parse_args()
    environment()
    mpl = prepare("mpl", args.mpl_sha256)
    ort = prepare("ort", "889281e9b54b65664b1628fa28bab05b1238f388ad30c179dbe5bc15655a7532",
                  f"https://codeload.github.com/microsoft/onnxruntime/tar.gz/{ORT}")
    sherpa = prepare("sherpa", "45d3376c4355a0d66a0408bc47e866a4717e13dc4e64780795a5b5c5589eab28",
                     f"https://codeload.github.com/k2-fsa/sherpa-onnx/tar.gz/{SHERPA}")
    verify(mpl / EIGEN, EIGEN)
    verify(mpl / KALDI, KALDI)
    version = sherpa / "sherpa-onnx/csrc/version.cc"
    text = version.read_text().replace("303ee519", SHERPA[:8]).replace(
        "Sun Nov 22 17:16:36 2026", "Sun Nov 22 23:27:58 2026 UTC")
    if SHERPA[:8] not in text:
        raise ValueError("Review Sherpa version metadata")
    if text != version.read_text():
        version.write_bytes(text.encode())
    deps = ort / "cmake/external/onnxruntime_external_deps.cmake"
    original = "if(NOT ONNX_CUSTOM_PROTOC_EXECUTABLE AND NOT onnxruntime_USE_VCPKG)"
    source_only = "if(FALSE) # Kova: build protoc from the pinned protobuf source"
    text = deps.read_text().replace(original, source_only)
    if text.count(source_only) != 1:
        raise ValueError("Review ORT protoc configuration")
    if text != deps.read_text():
        deps.write_bytes(text.encode())
    shim = ROOT / "apply.cmd"
    shim.write_text("@git apply --ignore-whitespace --whitespace=nowarn -p1 -\n")
    configure("o", ort / "cmake", "-Donnxruntime_BUILD_SHARED_LIB=ON",
              "-Dprotobuf_MSVC_STATIC_RUNTIME=OFF",
              "-Donnxruntime_BUILD_UNIT_TESTS=OFF", "-Donnxruntime_USE_TELEMETRY=OFF",
              "-DPatch_EXECUTABLE=" + shim.as_posix(),
              "-DFETCHCONTENT_SOURCE_DIR_EIGEN3=" + (mpl / EIGEN).as_posix())
    run("o.log", "cmake", "--build", "o", "-j4", "--target", "onnxruntime", "onnxruntime_providers_shared")
    provenance = {"ort": ORT, "sherpa": SHERPA, "mpl": args.mpl_sha256,
                  EIGEN: verify_compilation("o", EIGEN)}
    # The upstream CPU branch supplies only a .lib as IMPORTED_LOCATION
    # and leaves IMPORTED_IMPLIB empty. Shared CPU builds need both files.
    imported = sherpa / "cmake/onnxruntime.cmake"
    dll = "set(location_onnxruntime_lib $ENV{SHERPA_ONNXRUNTIME_LIB_DIR}/onnxruntime.dll)"
    condition = "if(SHERPA_ONNX_ENABLE_GPU OR BUILD_SHARED_LIBS)\n        " + dll
    text = imported.read_text().replace("if(SHERPA_ONNX_ENABLE_GPU)\n        " + dll, condition)
    if text.count(condition) != 1:
        raise ValueError("Review Sherpa's Windows ORT import")
    if text != imported.read_text():
        imported.write_bytes(text.encode())
    os.environ.update(SHERPA_ONNXRUNTIME_INCLUDE_DIR=(ort / "include/onnxruntime/core/session").as_posix(),
                      SHERPA_ONNXRUNTIME_LIB_DIR=(ROOT / "o").as_posix())
    configure("s", sherpa, "-DBUILD_SHARED_LIBS=ON", "-DSHERPA_ONNX_USE_STATIC_CRT=OFF",
              "-DSHERPA_ONNX_ENABLE_TTS=ON", "-DSHERPA_ONNX_ENABLE_PORTAUDIO=OFF",
              "-DSHERPA_ONNX_ENABLE_BINARY=OFF", "-DSHERPA_ONNX_USE_PRE_INSTALLED_ONNXRUNTIME_IF_AVAILABLE=ON",
              "-DFETCHCONTENT_SOURCE_DIR_EIGEN=" + (mpl / KALDI).as_posix())
    run("s.log", "cmake", "--build", "s", "-j4", "--target", "sherpa-onnx-c-api", "sherpa-onnx-cxx-api")
    provenance[KALDI] = verify_compilation("s", KALDI)
    out = ROOT / "candidate/lib"
    out.mkdir(parents=True, exist_ok=True)
    for build, base in [("o", "onnxruntime"), ("o", "onnxruntime_providers_shared"),
                        ("s", "sherpa-onnx-c-api"), ("s", "sherpa-onnx-cxx-api")]:
        for ext in (["dll"] if base.endswith("_shared") else ["dll", "lib"]):
            [file] = (ROOT / build).rglob(base + "." + ext)
            shutil.copyfile(file, out / file.name)
    smoke(out)
    provenance["outputs"] = {p.name: sha(p) for p in out.iterdir()}
    (out.parent / "SHA256SUMS").write_bytes("".join(
        f"{digest}  {name}\n" for name, digest in sorted(provenance["outputs"].items())
    ).encode("ascii"))
    provenance["dependencies"] = {
        p.as_posix(): sha(p) for b in ("o", "s")
        for p in sorted((Path(b) / "_deps").glob("*-subbuild/*-populate-prefix/src/*"))
        if p.is_file()
    }
    provenance["inputs"] = {str(p): sha(p) for p in [
        Path(__file__).relative_to(ROOT), Path("ort.tgz"), Path("sherpa.tgz"), Path("mpl.tgz"),
        deps.relative_to(ROOT), version.relative_to(ROOT), imported.relative_to(ROOT), shim.relative_to(ROOT),
        Path("tools.log"), Path("check.log"), Path("o.log"), Path("s.log"),
        *[Path(b) / file for b in ("o", "s") for file in ("build.ninja", "compile_commands.json", "CMakeCache.txt")],
    ]}
    (out.parent / "provenance.json").write_text(json.dumps(provenance, indent=2))
    print(json.dumps(provenance["outputs"], indent=2))


if __name__ == "__main__":
    main()
