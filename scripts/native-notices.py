"""Gather pinned license texts for review. Run from the build checkout."""

import argparse
import hashlib
from io import BytesIO
from pathlib import Path
import tarfile
from urllib.request import urlopen
from zipfile import ZipFile


SHERPA = "https://raw.githubusercontent.com/k2-fsa/sherpa-onnx/"
LINUX_REV = "38016c6e0622e90bf417c35e8b47e0eb805af417"
WINDOWS_REV = "52a0e1e979f752ffdcb383851a8c70614cb48486"
ORT = "https://raw.githubusercontent.com/microsoft/onnxruntime/v1.28.2/"
TEXTS = {
    "onnxruntime-1.28.2-LICENSE.txt": (
        ORT + "LICENSE",
        "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c",
    ),
    "onnxruntime-1.28.2-ThirdPartyNotices.txt": (
        ORT + "ThirdPartyNotices.txt",
        "0e07b95f3a8d6230037707c5c4a2b554d12c4cb67369669ac255635528ffcee2",
    ),
}

# Both archives say 2.0.3. Use the recipes at their embedded revisions.
# Verify entire archives before reading notices, including source comments.
GITHUB = "https://codeload.github.com/"
LINUX_SOURCES = {
    "kaldi-decoder-0.4.0": (
        GITHUB + "k2-fsa/kaldi-decoder/tar.gz/refs/tags/v0.4.0",
        "078f2ebb9927c19445096549f880b4ac6db14b7eeb263062f50697873901c955",
        ["LICENSE"],
    ),
    "kaldi-hmm-gmm-1.2.1": (
        GITHUB + "csukuangfj/kaldi-hmm-gmm/tar.gz/refs/tags/v1.2.1",
        "8344681ef464373bab54d548877ffa1cc82c16097e4f0975ce7b497c2e5b6e33",
        ["LICENSE"],
    ),
    "kaldi-native-fbank-1.23.1": (
        GITHUB + "csukuangfj/kaldi-native-fbank/tar.gz/refs/tags/v1.23.1",
        "c9722d55bf791d591baf6f79c8db8c66b7eeacf3bec59a4ac37864eacf2e8f37",
        ["LICENSE"],
    ),
    "kaldifst-1.9.0": (
        GITHUB + "k2-fsa/kaldifst/tar.gz/refs/tags/v1.9.0",
        "225d8377d1d262e3aedab23558fead106b4cbc83462fb29f1c5e7d9e3b0c14dd",
        ["LICENSE"],
    ),
    "openfst-1.8.5-2026-07-09": (
        GITHUB + "csukuangfj/openfst/tar.gz/refs/tags/v1.8.5-2026-07-09",
        "2ff712a32952fcb01d351121a6bc8ccf4fdc6b2aa06ce8df2b3095dedd518c0e",
        ["COPYING", "AUTHORS"],
    ),
    "portaudio": (
        "https://files.portaudio.com/archives/pa_stable_v190700_20210406.tgz",
        "47efbf42c77c19a05d22e627d42873e991ec0c1357219c0d74ce6a2948cb2def",
        ["LICENSE.txt"],
    ),
}
WINDOWS_SOURCES = {
    "kaldi-decoder-0.5.0": (
        GITHUB + "k2-fsa/kaldi-decoder/tar.gz/refs/tags/v0.5.0",
        "0c5a4f61971cd00a6030edb63eafb8834f9d83cdead0cfa58b6b5152a53b5049",
        ["LICENSE"],
    ),
    "kaldi-hmm-gmm-1.3.5": (
        GITHUB + "csukuangfj/kaldi-hmm-gmm/tar.gz/refs/tags/v1.3.5",
        "18a2345c2e235befa5a8a8fd0b35ceaa34db7e174bc9620774152bc09736c5a7",
        ["LICENSE"],
    ),
    "kaldi-native-fbank-1.23.3": (
        GITHUB + "csukuangfj/kaldi-native-fbank/tar.gz/refs/tags/v1.23.3",
        "1f14b426da8701b6e14acf6c72e7517f42710d7239dc2868e6610b8fc46ae4b0",
        ["LICENSE"],
    ),
    "kaldifst-1.9.2": (
        GITHUB + "k2-fsa/kaldifst/tar.gz/refs/tags/v1.9.2",
        "8007cfde794f6c5e287d0e5e22753c1cf3503c9b02512fbcd6dc5d75e5b41fa2",
        ["LICENSE"],
    ),
    "openfst-1.8.5-2026-11-21": (
        GITHUB + "csukuangfj/openfst/tar.gz/refs/tags/v1.8.5-2026-11-21",
        "9ea090fd9b17cf4edfbc47ab49f0645d1b70eb48cd21047c1897509c379a9ef1",
        ["COPYING", "AUTHORS"],
    ),
}
SOURCES = {
    "kaldi_native_io-1.23.2": (
        GITHUB + "csukuangfj/kaldi_native_io/tar.gz/refs/tags/v1.23.2",
        "8c0eadd3aa2d9cafe62e82c2e3075a57bc41cac7e83f9553671413f07b070426",
        ["LICENSE"],
    ),
    "simple-sentencepiece-0.7": (
        GITHUB + "pkufool/simple-sentencepiece/tar.gz/refs/tags/v0.7",
        "1748a822060a35baa9f6609f84efc8eb54dc0e74b9ece3d82367b7119fdc75af",
        ["LICENSE"],
    ),
    "utf8proc-2.12.0": (
        GITHUB + "JuliaStrings/utf8proc/tar.gz/refs/tags/v2.12.0",
        "f564011d38b2888d583d510b08e69ffa15aa117155db1b9b49ef1dfe1fa25111",
        ["LICENSE.md"],
    ),
    "json-3.12.0": (
        GITHUB + "nlohmann/json/tar.gz/refs/tags/v3.12.0",
        "4b92eb0c06d10683f7447ce9406cb97cd4b453be18d7279320f7b2f025c10187",
        ["LICENSE.MIT"],
    ),
    "hclust-cpp-2026-02-25": (
        GITHUB + "csukuangfj/hclust-cpp/tar.gz/refs/tags/2026-02-25",
        "8f14e024c709d73afb40ae69cb22de4b73dba67cbce40f2e518813da8139ab56",
        ["LICENSE"],
    ),
    "eigen-5.0.1": (
        "https://gitlab.com/libeigen/eigen/-/archive/5.0.1/eigen-5.0.1.tar.gz",
        "e9c326dc8c05cd1e044c71f30f1b2e34a6161a3b6ecf445d56b53ff1669e3dec",
        ["COPYING.README", "COPYING.MPL2", "COPYING.APACHE", "COPYING.BSD", "COPYING.MINPACK"],
    ),
}


def checked(data, digest, name):
    if hashlib.sha256(data).hexdigest() != digest:
        raise SystemExit(f"Unexpected SHA-256 for {name}")
    return data


def download(url, digest):
    with urlopen(url, timeout=60) as response:
        return checked(response.read(20_000_000), digest, url)


def speech_notices(build):
    revision, platform_sources = (
        (LINUX_REV, LINUX_SOURCES) if build == "linux" else (WINDOWS_REV, WINDOWS_SOURCES)
    )
    texts = {
        f"sherpa-onnx-2.0.3-{revision}-LICENSE.txt": download(
            SHERPA + revision + "/LICENSE",
            "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
        ),
    }
    for root, (url, digest, files) in (SOURCES | platform_sources).items():
        with tarfile.open(fileobj=BytesIO(download(url, digest)), mode="r:gz") as archive:
            def read(path):
                return archive.extractfile(f"{root}/{path}").read()

            for path in files:
                texts[f"{root}-{path.removesuffix('.txt')}.txt"] = read(path)
            if root.startswith("kaldifst-"):
                # Identical final comment in kaldi_native_io's basic-filebuf.h.
                header = read("kaldifst/csrc/basic-filebuf.h")
                texts["libcxx-basic-filebuf.txt"] = header[header.rindex(b"/*"):]
            elif root == "simple-sentencepiece-0.7":
                header = read("ssentencepiece/csrc/darts.h")
                texts["darts-clone.txt"] = header[:header.index(b"*/") + 2]
            elif root == "json-3.12.0":
                header = read("single_include/nlohmann/json.hpp")
                texts["json-3.12.0-attributions.txt"] = b"".join(sorted({
                    line for line in header.splitlines(keepends=True)
                    if line.startswith(b"// SPDX-FileCopyrightText:")
                }))

    rev = "febd4caeed32e33ad8b2e0bb5ea77542c40f18ec"
    data = download(
        GITHUB + "mborgerding/kissfft/zip/" + rev,
        "497103e664168ebe39580b757adbe616f6cf85a16572af581ca7bc42d0ab13fd",
    )
    with ZipFile(BytesIO(data)) as archive:
        # The BSD template alone omits the author's name and years.
        texts["kissfft-COPYING.txt"] = archive.read(f"kissfft-{rev}/COPYING")
        texts["kissfft-BSD-3-Clause.txt"] = archive.read(f"kissfft-{rev}/LICENSES/BSD-3-Clause")
    return texts


def llama_notices():
    crate = "llama-cpp-sys-2-0.1.161"
    paths = list(Path(".toolchain/cargo/registry/cache").glob(f"*/{crate}.crate"))
    if len(paths) != 1:
        raise SystemExit(f"expected one cached {crate}.crate")
    data = checked(
        paths[0].read_bytes(),
        "e9bea77fde41bbc15a278891cd5edd2ba07c5260d162614b41080ba1f100b39b",
        crate,
    )
    with tarfile.open(fileobj=BytesIO(data), mode="r:gz") as archive:
        def read(path, lines=None):
            data = archive.extractfile(f"{crate}/llama.cpp/{path}").read()
            return data if lines is None else b"".join(data.splitlines(keepends=True)[:lines])

        return {
            "llama.cpp-ggml-LICENSE.txt": read("LICENSE"),
            "cpp-httplib-LICENSE.txt": read("vendor/cpp-httplib/LICENSE"),
            "cpp-httplib-header.txt": read("vendor/cpp-httplib/httplib.h", 5),
            "rotate-bits-LICENSE.txt": read("vendor/hash/rotate-bits/LICENSE.md"),
            "xxhash-LICENSE.txt": read("vendor/hash/xxhash/LICENSE"),
            "xxhash-header.txt": read("vendor/hash/xxhash/xxhash.h", 34),
            "sha1.txt": read("vendor/hash/sha1/sha1.c", 4),
            "sha256.txt": read("vendor/hash/sha256/sha256.c", 3),
            "subprocess.txt": read("vendor/sheredom/subprocess.h", 31),
            "llamafile-sgemm.txt": read("ggml/src/ggml-cpu/llamafile/sgemm.cpp", 21),
            "YaRN-LICENSE.txt": download(
                "https://raw.githubusercontent.com/jquesnelle/yarn/"
                "a18e54988639030e706f6ff9db224cf74e08a65a/LICENSE",
                "c3ec00ded224ebaaa673373961babc2d79f3081914897f3325cb7927a76234c1",
            ),
        }


def cuda_license():
    # Only read the two LICENSE members. Never extract SDK files.
    for component in ("cuda_cudart-windows-x86_64-13.5.37", "libcublas-windows-x86_64-13.10.0.20"):
        stem = component + "-archive"
        with ZipFile(Path("target/cross-tools") / (stem + ".zip")) as archive:
            with archive.open(stem + "/LICENSE") as source:
                text = checked(
                    source.read(100_000),
                    "b305b6a8403837284106bed3b03aca0f7692ee321895a21aa9091757a5eebd64",
                    component,
                )
    return text


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build", choices=["linux", "windows-cpu", "windows-vulkan", "windows-cuda"])
    parser.add_argument("output", type=Path, help="new directory for review only")
    args = parser.parse_args()
    texts = {}
    if args.build != "windows-cpu":
        texts.update(llama_notices())
    if args.build == "windows-cuda":
        texts["NVIDIA-CUDA-13.5.0-LICENSE.txt"] = cuda_license()
    for name, (url, digest) in TEXTS.items():
        texts[name] = download(url, digest)
    texts.update(speech_notices(args.build))
    args.output.mkdir(parents=True)
    for name, text in texts.items():
        with (args.output / name).open("xb") as dest:
            dest.write(text)
    print("Partial notice set only. See docs/native-notices.md for outstanding checks.")


if __name__ == "__main__":
    main()
