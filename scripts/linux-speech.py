"""Build the Linux x64 speech libraries from pinned source under target/speech."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import runpy
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
WORK = ROOT / "target/speech"
CACHE = WORK / "downloads"
MPL = runpy.run_path(str(ROOT / "scripts/mpl-sources.py"))
NATIVE = runpy.run_path(str(ROOT / "scripts/native-notices.py"))
ORT = MPL["ORT"]
WRAPPER = "6314c7b252578dc0b8ddd3919b593c4359812818"
SHERPA = NATIVE["LINUX_REV"]
ORT_EIGEN = WORK / "mpl" / ("eigen-" + MPL["EIGEN"])
KALDI_EIGEN = WORK / "mpl/eigen-5.0.1"
EIGEN_TREES = {
    ORT_EIGEN: "ede8c6b9f0320b8d2f73fcb7d9c4a18f0dbfbcfa253e7f0ee5a42477267dde59",
    KALDI_EIGEN: "85d024a7e9df925ffe78edb92137b7439695082ee592c036c9f146e362d690fe",
}
ORT_DEPS = {
    "abseil_cpp": "b2bdcf6682d8cb53df365bcc5d6c318a22e55821d9978a10fdb61404c026daff",
    "date": "f4300b96f7a304d4ef9bf6e0fa3ded72159f7f2d0f605bdde3e030a0dba7cf9f",
    "flatbuffers": "57bd580c0772fd1a726c34ab8bf05325293bc5f9c165060a898afa1feeeb95e1",
    "json": "04022b05d806eb5ff73023c280b68697d12b93e1b7267a0b22a1a39ec7578069",
    "microsoft_gsl": "c9291d95f5f6e5c561990d06a589b01d89e553d0f366f0ce723dd1788e7a6076",
    "mp11": "81431bdc44c439a324e02c07ed067f8f556419fd86f2d8b486ff568df6aac899",
    "onnx": "8dc1181d33529a1249e031226126d0699ac9bdfc571ee530ee3a12f4656f2be3",
    "protobuf": "6a31b662deaeb0ac35e6287bda2f3369b19836e6c9f8828d4da444346f420298",
    "protoc_linux_x64": "3a4c1e5f2516c639d3079b1586e703fc7bcfa2136d58bda24d1d54f949c315e8",
    "pytorch_cpuinfo": "2ed3ebc6c2656cc0aafc7af319e5cb0f97cc9b415eae180f566def84f1ca6a29",
    "re2": "a835fe55fbdcd8e80f38584ab22d0840662c67f2feb36bd679402da9641dc71e",
    "safeint": "3ffbd9a2fdff45da77da3e7269e9aa512ea43bed5c38ce8fd8f3d1068a032c3f",
}
digest = MPL["digest"]
INPUTS = {}
PKG = "sherpa-onnx-v2.0.3-linux-x64-static-lib"
STATIC = """sherpa-onnx-c-api sherpa-onnx-core kaldi-hmm-gmm-core kaldi-native-io-core
kaldi-decoder-core sherpa-onnx-kaldifst-core sherpa-onnx-fstfar sherpa-onnx-fst
kaldi-native-fbank-core kissfft-float onnxruntime ssentencepiece_core utf8proc""".split()
LIBS = STATIC + ["sherpa-onnx-cxx-api", "sherpa-onnx-portaudio_static"]
KISSFFT = "febd4caeed32e33ad8b2e0bb5ea77542c40f18ec"


def fetch(name, url, expected):
    path = CACHE / name
    if not path.exists():
        tmp = path.with_suffix(".part")
        subprocess.run(["curl", "-qfsSL", "--retry", "3", "--proto", "=https",
                        "-o", tmp, url], check=True)
        if digest(tmp) != expected:
            raise ValueError(f"Unexpected download: {name}")
        tmp.rename(path)
    if digest(path) != expected:
        raise ValueError(f"Unexpected digest: {name}")
    INPUTS[name] = {"url": url, "sha256": expected}
    return path


def source(repo, rev, sha):
    name = repo.split("/")[-1]
    path = fetch(name + ".tar.gz", f"https://codeload.github.com/{repo}/tar.gz/{rev}", sha)
    with tarfile.open(path) as tar:
        tar.extractall(WORK, filter="data")
    return WORK / f"{name}-{rev}"


def manifest(tree):
    if not tree.is_dir():
        raise FileNotFoundError(tree)
    return "".join(f"{digest(p)}  {p.relative_to(tree)}\n"
                   for p in sorted(tree.rglob("*")) if p.is_file()).encode()


def verify_eigen():
    for tree, expected in EIGEN_TREES.items():
        data = manifest(tree)
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError(f"Unexpected Eigen tree: {tree}")
        (WORK / (tree.name + ".sha256")).write_bytes(data)


def compare_mpl():
    with tempfile.TemporaryDirectory(dir=WORK) as tmp:
        stage = MPL["build"](Path(tmp), CACHE)
        archive, = stage.glob("*.tar.gz")
        with tarfile.open(archive) as tar:
            tar.extractall(tmp, filter="data")
        for tree in EIGEN_TREES:
            packed = Path(tmp) / archive.name.removesuffix(".tar.gz") / tree.name
            if manifest(packed) != manifest(tree):
                raise ValueError(f"MPL archive differs from build: {tree.name}")
        shutil.copytree(stage, WORK / "mpl-package" / stage.name, dirs_exist_ok=True)


def record_sources():
    # Hash actual post-configure trees, including upstream's local changes.
    sources = [WORK / f"onnxruntime-{ORT}", WORK / f"onnxruntime-build-{WRAPPER}",
               WORK / f"sherpa-onnx-{SHERPA}", WORK / "sherpa-deps",
               *(WORK / "ort-build/_deps").glob("*-src")]
    evidence = WORK / "sources"
    evidence.mkdir(exist_ok=True)
    for tree in sources:
        (evidence / (tree.name + ".sha256")).write_bytes(manifest(tree))
    for name in ("linux-speech.py", "native-notices.py", "mpl-sources.py"):
        shutil.copyfile(ROOT / "scripts" / name, evidence / name)
    (WORK / "sources.sha256").write_bytes(manifest(evidence))


def run(*cmd):
    print(*cmd, flush=True)
    with (WORK / "commands.jsonl").open("a") as stream:
        print(json.dumps(list(map(str, cmd))), file=stream)
    subprocess.run(cmd, cwd=WORK, check=True)


def configure(src, build, install, *flags):
    prefix = f"-ffile-prefix-map={WORK}=/kova-speech"
    run("cmake", "-G", "Ninja", "-S", src, "-B", build,
        "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON",
        f"-DCMAKE_INSTALL_PREFIX={install}", "-DCMAKE_INSTALL_LIBDIR=lib",
        f"-DCMAKE_C_FLAGS={prefix}", f"-DCMAKE_CXX_FLAGS={prefix}",
        "-DCMAKE_FIND_USE_PACKAGE_REGISTRY=OFF", "-DCMAKE_POLICY_VERSION_MINIMUM=3.5",
        "-DFETCHCONTENT_TRY_FIND_PACKAGE_MODE=NEVER",
        "--compile-no-warning-as-error", *flags)


def check_ort_inputs():
    build = WORK / "ort-build"
    cache = (build / "CMakeCache.txt").read_text().splitlines()
    if f"FETCHCONTENT_SOURCE_DIR_EIGEN3:PATH={ORT_EIGEN}" not in cache:
        raise ValueError("Wrong ORT Eigen directory")
    used = set()
    for info in (build / "_deps").glob("*-subbuild/*-prefix/src/*-stamp/*-urlinfo.txt"):
        for line in info.read_text().splitlines():
            if line.startswith("url(s)="):
                used.add(Path(line.removeprefix("url(s)=")))
    if used != {CACHE / f"{name}.zip" for name in ORT_DEPS if name != "protoc_linux_x64"}:
        raise ValueError(f"Review ORT dependency paths: {used}")
    with zipfile.ZipFile(CACHE / "protoc_linux_x64.zip") as archive:
        if archive.read("bin/protoc") != (WORK / "bin/protoc").read_bytes():
            raise ValueError("Unexpected protoc executable")
    libs = (build / "static_libs.txt").read_text().splitlines()
    if not libs or any(not Path(lib).resolve().is_relative_to(build) for lib in libs):
        raise ValueError("Review ORT static library paths")


def configure_ort(resume):
    for repo, revision, sha in (
        ("microsoft/onnxruntime", ORT,
         "889281e9b54b65664b1628fa28bab05b1238f388ad30c179dbe5bc15655a7532"),
        ("csukuangfj/onnxruntime-build", WRAPPER,
         "eb4197b30e7b8350f34e69c1deb4e807159d7b377e640146d545e95e7d48d7a5"),
    ):
        if resume:
            fetch(repo.split("/")[-1] + ".tar.gz",
                  f"https://codeload.github.com/{repo}/tar.gz/{revision}", sha)
        else:
            source(repo, revision, sha)
    src = WORK / f"onnxruntime-{ORT}"
    wrapper = WORK / f"onnxruntime-build-{WRAPPER}"
    for patch in MPL["PATCHES"]:
        if digest(src / "cmake/patches/eigen" / patch) != MPL["INPUTS"][patch][1]:
            raise ValueError(patch)
    deps = src / "cmake/deps.txt"
    # Local archive paths preserve upstream's FetchContent hash checks and patches.
    # Unexpected dependencies fail at configure time instead of downloading.
    with tarfile.open(CACHE / "onnxruntime.tar.gz") as tar:
        text = tar.extractfile(f"{src.name}/cmake/deps.txt").read().decode()
    for line in text.splitlines():
        name = line.split(";")[0]
        if name in ORT_DEPS:
            _, url, sha1 = line.split(";")
            path = fetch(name + ".zip", url, ORT_DEPS[name])
            if hashlib.sha1(path.read_bytes()).hexdigest() != sha1:
                raise ValueError(name)
            text = text.replace(url, str(path))
    if resume:
        return
    deps.write_text(text.replace("https://", "/missing-ort-dependency/"))
    with zipfile.ZipFile(CACHE / "protoc_linux_x64.zip") as archive:
        protoc = Path(archive.extract("bin/protoc", WORK))
        protoc.chmod(0o755)
    # An archive has no Git metadata. Avoid embedding Kova's enclosing checkout.
    cmake = src / "cmake/CMakeLists.txt"
    text = cmake.read_text()
    start = text.index("  execute_process(COMMAND ${GIT_EXECUTABLE} log -1 --format=%h")
    end = text.index("  string(APPEND ORT_BUILD_INFO", start)
    cmake.write_text(text[:start] + f"  set(ORT_GIT_BRANCH HEAD)\n  set(ORT_GIT_COMMIT {ORT})\n" + text[end:])
    configure(wrapper / "static_lib", "ort-build", WORK / "ort-install",
              f"-DONNXRUNTIME_SOURCE_DIR={src}", "-Donnxruntime_BUILD_UNIT_TESTS=OFF",
              f"-DONNX_CUSTOM_PROTOC_EXECUTABLE={protoc}",
              f"-DFETCHCONTENT_SOURCE_DIR_EIGEN3={ORT_EIGEN}")


def configure_sherpa():
    src = source("k2-fsa/sherpa-onnx", SHERPA,
                 "39416f4bcb4e0535908bda03991c0a5580214617135057f653124b45eb783086")
    version = src / "sherpa-onnx/csrc/version.cc"
    version.write_text("// Modified by Kova to record the pinned Sherpa checkout.\n" +
                       version.read_text().replace("303ee519", SHERPA[:8])
                       .replace("Sun Nov 22 17:16:36 2026", "Sun Nov 22 10:36:20 2026"))
    deps = WORK / "sherpa-deps"
    flags = [f"-DFETCHCONTENT_SOURCE_DIR_EIGEN={KALDI_EIGEN}"]
    for root, (url, sha, _) in (NATIVE["SOURCES"] | NATIVE["LINUX_SOURCES"]).items():
        if root.startswith("eigen-"):
            continue
        archive = fetch(root + ".tar.gz", url, sha)
        with tarfile.open(archive) as tar:
            tar.extractall(deps, filter="data")
        key = re.split(r"-(?=\d)", root, maxsplit=1)[0]
        if key != "simple-sentencepiece":
            key = key.replace("-", "_")
        flags.append(f"-DFETCHCONTENT_SOURCE_DIR_{key.upper()}={deps / root}")
    archive = fetch("kissfft.zip", NATIVE["GITHUB"] + "mborgerding/kissfft/zip/" + KISSFFT,
                    "497103e664168ebe39580b757adbe616f6cf85a16572af581ca7bc42d0ab13fd")
    with zipfile.ZipFile(archive) as zip_file:
        zip_file.extractall(deps)
    ort = WORK / "ort-install"
    os.environ.update(SHERPA_ONNXRUNTIME_INCLUDE_DIR=str(ort / "include"),
                      SHERPA_ONNXRUNTIME_LIB_DIR=str(ort / "lib"))
    configure(src, "sherpa-build", WORK / PKG,
              "-DBUILD_SHARED_LIBS=OFF", "-DSHERPA_ONNX_ENABLE_BINARY=ON",
              "-DSHERPA_ONNX_ENABLE_WEBSOCKET=OFF", "-DSHERPA_ONNX_BUILD_C_API_EXAMPLES=OFF",
              "-DSHERPA_ONNX_USE_PRE_INSTALLED_ONNXRUNTIME_IF_AVAILABLE=ON",
              "-DFETCHCONTENT_FULLY_DISCONNECTED=ON",
              f"-DFETCHCONTENT_SOURCE_DIR_KISSFFT={deps / ('kissfft-' + KISSFFT)}", *flags)


def check_headers(build, tree):
    path = WORK / build
    with (path / "headers.txt").open("wb") as out:
        subprocess.run(["ninja", "-t", "deps"], cwd=path, stdout=out, check=True)
    headers = set()
    for line in (path / "headers.txt").read_text().splitlines():
        if line.startswith("    ") and "/Eigen/" in line:
            header = (path / line.strip()).resolve()
            if not header.is_relative_to(tree):
                raise ValueError(f"Unexpected Eigen header: {header}")
            headers.add(header)
    if not headers:
        raise ValueError(f"No Eigen headers in {build}")
    (path / "included-eigen.sha256").write_text("".join(
        f"{digest(p)}  {p.relative_to(tree)}\n" for p in sorted(headers)))
    print(build, len(headers), "Eigen headers")


def package():
    dest = WORK / PKG
    lib = dest / "lib"
    lib.mkdir(parents=True, exist_ok=True)
    for name in LIBS:
        directory = WORK / ("ort-install/lib" if name == "onnxruntime" else "sherpa-build")
        archive, = directory.rglob(f"lib{name}.a")
        shutil.copyfile(archive, lib / archive.name)
    if set(lib.iterdir()) != {lib / f"lib{name}.a" for name in LIBS}:
        raise ValueError("Unexpected staged library")
    for path in lib.iterdir():
        if b"/home/" in path.read_bytes():
            raise ValueError(f"Home directory path in {path.name}")
    # Link in sherpa-onnx-sys order. Run the C API and create an ORT environment.
    test = WORK / "smoke.cc"
    test.write_text(r"""
#include <cstdio>
#include "onnxruntime_c_api.h"
#include "sherpa-onnx/c-api/c-api.h"
int main() {
  const OrtApi *api = OrtGetApiBase()->GetApi(ORT_API_VERSION);
  OrtEnv *env = nullptr;
  if (!api || api->CreateEnv(ORT_LOGGING_LEVEL_WARNING, "test", &env)) return 1;
  api->ReleaseEnv(env);
  std::printf("%s %s %s\n", SherpaOnnxGetVersionStr(), SherpaOnnxGetGitSha1(),
              SherpaOnnxGetOnnxruntimeVersionStr());
}
""")
    run("g++", "-Iort-install/include", f"-Isherpa-onnx-{SHERPA}",
        test, "-o", "smoke", "-Wl,-Map=smoke.map",
        *(lib / f"lib{name}.a" for name in STATIC), "-lm", "-lpthread", "-ldl")
    result = subprocess.check_output([WORK / "smoke"], text=True)
    if result.strip() != f"2.0.3 {SHERPA[:8]} 1.28.2":
        raise ValueError(result)
    (WORK / "smoke.txt").write_text(result)
    with (WORK / "smoke.elf").open("w") as stream:
        subprocess.run(["readelf", "-dV", WORK / "smoke"], stdout=stream, check=True)
    (WORK / "libraries.sha256").write_bytes(manifest(dest))
    output = WORK / (PKG + ".tar.bz2")
    with tarfile.open(output, "w:bz2") as tar:
        for path in sorted(lib.glob("*.a")):
            info = tarfile.TarInfo(str(path.relative_to(WORK)))
            info.size = path.stat().st_size
            with path.open("rb") as stream:
                tar.addfile(info, stream)
    (WORK / "archive.sha256").write_text(f"{digest(output)}  {output.name}\n")
    print(result, digest(output), output)


def record_provenance():
    files = ["inputs.json", "versions.txt", "commands.jsonl", "sources.sha256",
             "archive.sha256", "libraries.sha256", "smoke.cc", "smoke.map", "smoke.txt",
             "smoke.elf", "ort-build/static_libs.txt", "bin/protoc",
             *(tree.name + ".sha256" for tree in EIGEN_TREES)]
    for build in ("ort-build", "sherpa-build"):
        for name in ("CMakeCache.txt", "compile_commands.json", "headers.txt", "included-eigen.sha256"):
            files.append(f"{build}/{name}")
    sums, = WORK.glob("mpl-package/*/MPL-SHA256SUMS")
    files.append(str(sums.relative_to(WORK)))
    (WORK / "provenance.sha256").write_text("".join(
        f"{digest(WORK / name)}  {name}\n" for name in sorted(files)))


def environment():
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise RuntimeError("Linux x86_64 required")
    os.environ.update(CC="gcc", CXX="g++", LC_ALL="C", SOURCE_DATE_EPOCH="1795305600",
                      CMAKE_BUILD_PARALLEL_LEVEL="5", GIT_CEILING_DIRECTORIES=str(WORK))


def build(resume):
    environment()
    CACHE.mkdir(parents=True, exist_ok=True)
    if not resume and (WORK / "ort-build").exists():
        raise FileExistsError("Use --resume for a trusted interrupted build, or move target/speech aside")
    with (WORK / "versions.txt").open("w") as versions:
        for tool in ("gcc", "g++", "ar", "ld", "ninja", "cmake", "python3", "patch"):
            subprocess.run([tool, "--version"], stdout=versions, check=True)
    for name, (url, sha) in MPL["INPUTS"].items():
        fetch(name, url, sha)
    if not resume:
        MPL["unpack"](CACHE, WORK / "mpl")
    verify_eigen()
    configure_ort(resume)
    check_ort_inputs()
    run("cmake", "--build", "ort-build", "-j5")
    run("cmake", "--install", "ort-build")
    check_headers("ort-build", ORT_EIGEN)
    configure_sherpa()
    (WORK / "inputs.json").write_text(json.dumps(INPUTS, indent=2, sort_keys=True) + "\n")
    run("cmake", "--build", "sherpa-build", "-j5", "--target",
        *(f"lib{name}.a" for name in LIBS if name != "onnxruntime"))
    check_headers("sherpa-build", KALDI_EIGEN)
    verify_eigen()
    compare_mpl()
    record_sources()
    package()
    record_provenance()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--resume", action="store_true", help="Reuse a trusted local ORT Ninja build")
    build(parser.parse_args().resume)
