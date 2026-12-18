"""Build a pinned optional Vulkan speech server locally on Windows x64."""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


SOURCES = {
    "qwen": ("ServeurpersoCom/qwentts.cpp", "f7e9ad57e01b2fb6a3f55785d683e09a19cc0153",
             "tts-server", "qwen-tts-server.exe", "GGML_VULKAN"),
    "s2": ("rodrigomatta/s2.cpp", "2c33261938da1a41d713768b1b391b4d368d7d2c",
           "s2", "s2.exe", "S2_VULKAN"),
}


def checkout(src, repo, revision):
    # The verified superproject gitlink pins the matching ggml revision.
    def git(*args):
        return subprocess.check_output(
            ["git", "-c", "core.autocrlf=false", "-C", src, *args], text=True
        ).strip()

    src.mkdir()
    git("init", "-q")
    git("fetch", "--depth=1", "--no-tags", f"https://github.com/{repo}.git", revision)
    if git("rev-parse", "FETCH_HEAD") != revision:
        raise ValueError("Unexpected source revision")
    git("checkout", "--detach", revision)
    git("submodule", "update", "--init", "--depth=1", "--checkout", "--", "ggml")
    if git("-C", "ggml", "rev-parse", "HEAD") != git("rev-parse", "HEAD:ggml"):
        raise ValueError("Unexpected ggml revision")


def verify(exe, engine):
    with exe.open("rb") as f:
        if f.read(2) != b"MZ":
            raise ValueError("Missing executable header")
        f.seek(60)
        f.seek(int.from_bytes(f.read(4), "little"))
        if f.read(6) != b"PE\0\0\x64\x86":
            raise ValueError("Expected Windows x64 executable")
    # Run away from the build tree to catch missing DLLs. Qwen returns 1 for usage.
    env = dict(os.environ, PATH=str(Path(os.environ["SystemRoot"]) / "System32"))
    result = subprocess.run([exe, "--help"], cwd=exe.parent, env=env,
                            capture_output=True, timeout=30)
    flags = [b"--host", b"--port", b"--model"]
    flags += [b"--codec", b"--device"] if engine == "qwen" else [b"--server", b"--vulkan"]
    if result.returncode != int(engine == "qwen") or any(
        flag not in result.stdout + result.stderr for flag in flags
    ):
        raise RuntimeError(f"Server probe failed ({result.returncode}). Check VC++ and Vulkan.")


def install(engine, destination):
    repo, revision, target, name, option = SOURCES[engine]
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        src, build = root / "src", root / "b"
        checkout(src, repo, revision)
        # Keep ggml's nested shader compiler under the MSVC path limit.
        include = root / "short.cmake"
        include.write_text('set_property(DIRECTORY PROPERTY EP_BASE "${CMAKE_BINARY_DIR}/ep")\n')
        subprocess.run(["cmake", "-S", src, "-B", build, "-G", "Ninja",
                        "-DCMAKE_BUILD_TYPE=Release", "-DBUILD_SHARED_LIBS=OFF",
                        "-DGGML_BUILD_TESTS=OFF", "-DGGML_BUILD_EXAMPLES=OFF",
                        f"-DCMAKE_PROJECT_INCLUDE={include.as_posix()}", f"-D{option}=ON"],
                       check=True)
        subprocess.run(["cmake", "--build", build, "--target", target, "--parallel", "3"],
                       check=True, env=dict(os.environ, CMAKE_BUILD_PARALLEL_LEVEL="3"))
        with tempfile.TemporaryDirectory(dir=destination) as stage:
            exe = Path(stage) / name
            shutil.copyfile(build / f"{target}.exe", exe)
            verify(exe, engine)
            digest = hashlib.sha256(exe.read_bytes()).hexdigest()
            exe.replace(destination / name)
            print(f"{destination / name} CLI probe passed. SHA256 {digest}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", choices=SOURCES)
    parser.add_argument("--accept-fish-license", action="store_true")
    args = parser.parse_args()
    if args.engine == "s2" and not args.accept_fish_license:
        parser.error("Review https://github.com/rodrigomatta/s2.cpp/blob/"
                     f"{SOURCES['s2'][1]}/LICENSE.md before using --accept-fish-license")
    if os.name != "nt" or not os.environ.get("VULKAN_SDK"):
        parser.error("Use an x64 Windows MSVC developer shell with the Vulkan SDK installed")
    data = os.environ.get("KOVA_DATA_DIR") or Path(os.environ["LOCALAPPDATA"]) / "kova"
    install(args.engine, Path(data).resolve() / "bin")
