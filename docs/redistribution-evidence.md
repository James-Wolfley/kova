# Native redistribution evidence

These comparisons cover the [inspected Kova builds](native-notices.md).
Repeat them on the files selected for distribution. All digests below
use SHA-256 unless labeled otherwise.

## Sherpa revisions

Both [release archives](https://github.com/k2-fsa/sherpa-onnx/releases/tag/v2.0.3)
report 2.0.3. The [release script](https://github.com/k2-fsa/sherpa-onnx/blob/52a0e1e979f752ffdcb383851a8c70614cb48486/new-release.sh#L14-L32)
writes the checkout's short commit ID and date into `version.cc`.
`strings` found `38016c6e` in the Linux core library and `target/release/kova`.
The Windows C API DLL in the archive and all three package ZIPs contained
`52a0e1e9`. The C++ DLL imports `SherpaOnnxGetGitSha1` from the C API.

| Download or member | SHA-256 |
| --- | --- |
| `sherpa-onnx-v2.0.3-linux-x64-static-lib.tar.bz2` | `f927e695d29b8c7ea3fda97eed215204b210fd57f9faf990a93377bac098ad57` |
| `lib/libsherpa-onnx-core.a` | `b7f30f2962821f0c81caba896ef3dc198863aa383e18e9a303e9590aaf55dd9f` |
| `sherpa-onnx-v2.0.3-win-x64-shared-MD-Release-lib.tar.bz2` | `4c5f21e6c72ae45cb66138bfe953f573413461a2d45553baf7843f3bec1db288` |
| `lib/sherpa-onnx-c-api.dll` | `b8671426ee248d5f4ee37b26df457a14453bb32b03d463059c01294b372233da` |
| `lib/sherpa-onnx-cxx-api.dll` | `3047b4d6912e420e8fcb0d07ddd8437684dba70e0a2746f18388c11cb6e2987c` |

The [changes since the Linux tag](https://github.com/k2-fsa/sherpa-onnx/compare/38016c6e0622e90bf417c35e8b47e0eb805af417...52a0e1e979f752ffdcb383851a8c70614cb48486)
include five [dependency updates](native-notices.md#embedded-speech-dependencies).
All ten source archive hashes matched the respective recipes. Each pair
had identical root license files. OpenFst's `AUTHORS` and kaldifst's
`basic-filebuf.h` also matched across versions. Both sets of decoder,
HMM/GMM and fbank recipes pin Eigen 5.0.1. Confirm actual header trees and
local patches separately. The embedded IDs identify candidate revisions
even when the builder changes files before compilation.

## ONNX Runtime

Both [runtime downloads](https://github.com/csukuangfj/onnxruntime-libs/releases/tag/v1.28.2)
matched Sherpa v2.0.3's CMake pins. Hashing the uncompressed members
gave the same results as hashing their counterparts in the Sherpa archives.
Both DLLs also matched all three Windows package ZIPs.

| Download or member | Digest |
| --- | --- |
| `onnxruntime-linux-x64-static_lib-1.28.2-glibc2_17.zip` | `2dada92465b40a16fb5011956d93eaf90e3091cf621a953e5371a5e6a687794e` |
| `lib/libonnxruntime.a` | `2091ef9d1aa07dadb7464426779ebb5852eb9d5d9a0b2bacd52e752ff3401bf5` |
| `onnxruntime-win-x64-MD-Release-1.28.2.tar.bz2` | `cdb3c68e317db991f85504e0f0ce5959528fba2c240b6c22e93366e80b3d2d58` |
| `lib/onnxruntime.dll` | `422d776ab0e3218260f7f628fcb84606aaa5c21116f720c8619a6da5e0b2e0f9` |
| `lib/onnxruntime_providers_shared.dll` | `0190137dee4933261c065c5d030c3568a68c7aa43cad942b4726a07011738bc2` |

`strings` on the archive library and main DLL found `ORT Build Info`
with `HEAD`, `Release`, `fp8-kv-cache=1` and commit prefixes `33ca96282`
and `33ca962` respectively. Both match Microsoft's [v1.28.2 commit](https://github.com/microsoft/onnxruntime/commit/33ca9628233dc8f002435e868d4c2e9f82766ca1).
The [Windows workflow](https://github.com/csukuangfj/onnxruntime-libs/blob/0bc36996aa3b80b98ba9d657b4432db20f559a8e/.github/workflows/windows-x64.yaml)
can reuse cached builds. The likely [Windows job](https://github.com/csukuangfj/onnxruntime-libs/actions/runs/34078619639/job/101609495550)
and [Linux job](https://github.com/csukuangfj/onnxruntime-build/actions/runs/33741118168/job/100603010966)
both ran compilation. Neither the commit strings nor the download
hashes establish the local changes or dependency overrides. Obtain build
logs and dependency records tied to these hashes for both platforms, or
rebuild from recorded inputs. Check the Linux static build separately
from the shared library workflows. The [upstream README](https://github.com/csukuangfj/onnxruntime-libs/blob/v1.28.2/README.md)
points to a separate [Linux static recipe](https://github.com/csukuangfj/onnxruntime-build/blob/6314c7b252578dc0b8ddd3919b593c4359812818/.github/workflows/linux-217.yaml)
and [build script](https://github.com/csukuangfj/onnxruntime-build/blob/6314c7b252578dc0b8ddd3919b593c4359812818/build-static_lib.sh).
The [Linux Sherpa job](https://github.com/k2-fsa/sherpa-onnx/actions/runs/45014220298/job/137182938839)
and [Windows Sherpa job](https://github.com/csukuangfj/sherpa-onnx/actions/runs/45112060629/job/137486535579)
match the embedded revisions. No public attestation linking these four
archive hashes to the exact Eigen trees was available during review.
The Windows recipe copies `GIT_COMMIT_ID` and notices from Microsoft's ZIP
while using its own compiled DLLs.

## Eigen source

The following source downloads worked and matched the recipe pins:

* Kaldi: [Eigen 5.0.1](https://gitlab.com/libeigen/eigen/-/archive/5.0.1/eigen-5.0.1.tar.gz),
  `e9c326dc8c05cd1e044c71f30f1b2e34a6161a3b6ecf445d56b53ff1669e3dec`.
* ORT: [Eigen 1d8b82b](https://github.com/eigen-mirror/eigen/archive/1d8b82b0740839c0de7f1242a3585e3390ff5f33/eigen-1d8b82b0740839c0de7f1242a3585e3390ff5f33.zip),
  `6a60d76351f97132669daeeb721d6bf14b008101883ad2d687a3201c5c461eb0`.
  The [manifest](https://github.com/microsoft/onnxruntime/blob/33ca9628233dc8f002435e868d4c2e9f82766ca1/cmake/deps.txt)
  specifies SHA-1 `05b19b49e6fbb91246be711d801160528c135e34`.

The [ORT recipe](https://github.com/microsoft/onnxruntime/blob/33ca9628233dc8f002435e868d4c2e9f82766ca1/cmake/external/eigen.cmake)
applies both patches below without an architecture guard. Both applied
cleanly in order with `patch --binary --ignore-whitespace -p1` at the
extracted Eigen root. The first also changes `Eigen/src/Core/RandomImpl.h`.

1. [s390x-build.patch](https://raw.githubusercontent.com/microsoft/onnxruntime/33ca9628233dc8f002435e868d4c2e9f82766ca1/cmake/patches/eigen/s390x-build.patch)
   `6d41f4504f665bc591336c668a1aa16ffc5e0f02fe9c2f9c46c6f5660b54c849`
2. [s390x-build-werror.patch](https://raw.githubusercontent.com/microsoft/onnxruntime/33ca9628233dc8f002435e868d4c2e9f82766ca1/cmake/patches/eigen/s390x-build-werror.patch)
   `a1a7b0ca8382cb00542587b6bc725f59abd59ad5bb491825f7876ad6e344ef0b`

Before distribution, confirm the actual trees for Kaldi and ORT, including
any additional changes. Archive the corresponding covered sources with
their license files and notices. Give recipients a working source link in
the distributed notices and verify the download without maintainer access.
These recipe links alone leave that step open.

## llama.cpp Unicode tables

The [generator](https://github.com/ggml-org/llama.cpp/blob/d81235049384534c167caea52b85a694f6103d14/scripts/gen-unicode-data.py)
reproduced every data row in `llama-cpp-sys-2` 0.1.161's `src/unicode-data.cpp`
when supplied [UnicodeData.txt 15.1.0](https://www.unicode.org/Public/15.1.0/ucd/UnicodeData.txt)
instead of `UCD/latest` and Python `unicodedata` 16.0.0 for normalization.
This identifies compatible inputs. The original Python version remains unknown.

* Input text: `2fc713e6a31a87c4850a37fe2caffa4218180fadb5de86b43a143ddb4581fb86`.
* Vendored C++: `95170cd1c105a5b41a1b2dce73b0fae8ce8011ef7897600828bb2babe8b26e5d`.
* `grep -E '^\{?0x'` on either file of C++ code, preserving LF endings:
  `147939fa3f85bc6459d906ca6ad8eb9d0966248b0ae9739db9f30a0470e6b8cd`.
  This excludes differing declarations and comments.

For each table, concatenate its hexadecimal values as little-endian
32-bit words in source order, including zero padding on flag fields.
The five sequences cover 2,273 flag rows, 25 whitespace entries, 1,433
lowercase pairs, 1,450 uppercase pairs and 1,828 normalization ranges.
Each complete sequence occurred once in Linux `target/release/kova`
and in each Vulkan and CUDA ZIP's `kova.exe`. None occurred in the CPU ZIP's
executable.

Ship [the attribution and license](llama-unicode.txt) for these tables.
It preserves the [UCD credit](https://www.unicode.org/Public/15.1.0/ucd/ReadMe.txt)
and includes [Unicode License V3](https://www.unicode.org/license.txt),
digest `e7a93b009565cfce55919a381437ac4db883e9da2126fa28b91d12732bc53d96`
for the license alone. Keep utf8proc's own notices separately.
