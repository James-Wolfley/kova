# Native runtime notices for Kova

Hold binary distribution until the package carries the reviewed notices and
the checks below pass. The CUDA build also needs distribution terms covering
NVIDIA's libraries. This inventory supplements [the Cargo and manual download
checklist](third-party.md). It covers the build inputs at `5dced58`.

## What ships

| Package | Native code in the package | External runtime |
| --- | --- | --- |
| Windows x64 CPU | Four speech DLLs listed below | Windows and Visual C++ x64 |
| Windows x64 Vulkan | Same four DLLs plus llama.cpp and ggml in `kova.exe` | Same prerequisites plus `vulkan-1.dll` and a Vulkan driver |
| Windows x64 CUDA cross-build | Vulkan build components plus three NVIDIA DLLs listed below | Vulkan prerequisites plus a compatible NVIDIA driver |
| Linux x64 Vulkan | Static speech libraries, llama.cpp and ggml in `kova` | System libraries including the Vulkan loader and PipeWire |

The Windows DLLs in the three inspected `target/packages` ZIPs matched the
corresponding members of the pinned upstream archives by SHA-256.
Inspect each final ZIP separately.
Run `objdump -p` on the executable and every DLL and check `DLL Name` entries.
Imports alone miss runtime loading and unused but distributed DLLs.

The Windows import trees include `MSVCP140.dll`, `MSVCP140_1.dll`,
`VCRUNTIME140.dll`, `VCRUNTIME140_1.dll` and Windows Universal CRT APIs.
Direct users to the [Microsoft x64 v14 Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist)
at least as recent as the build tools. Keep Windows components, SDK files,
the Vulkan loader and GPU drivers out of the ZIP. Bundling Microsoft files
requires a separate [redistribution review](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files).

The inspected Linux Vulkan executable lists `libbz2.so.1.0`, `libstdc++.so.6`,
`libm.so.6`, `libvulkan.so.1`, `libpipewire-0.3.so.0`, `libgcc_s.so.1`,
`libc.so.6` and `ld-linux-x86-64.so.2` in `readelf -d`. Repeat on the release
binary. `scripts/release.py` selects Linux Vulkan. A separate Linux CUDA build
needs its own link and toolkit review.

## Speech libraries

[sherpa-onnx v2.0.3](https://github.com/k2-fsa/sherpa-onnx/releases/tag/v2.0.3)
provides both archives. Their SHA-256 values matched the pins in
[`cross/base.sh`](../scripts/cross/base.sh) for `win-x64-shared-MD-Release-lib`
and [`bootstrap-linux.sh`](../scripts/bootstrap-linux.sh) for `linux-x64-static-lib`.
Neither archive contained a license or notice file.
The [embedded revisions](redistribution-evidence.md#sherpa-revisions) differ.
Use the [Linux recipes](https://github.com/k2-fsa/sherpa-onnx/tree/38016c6e0622e90bf417c35e8b47e0eb805af417/cmake)
for the static archive and the [Windows recipes](https://github.com/k2-fsa/sherpa-onnx/tree/52a0e1e979f752ffdcb383851a8c70614cb48486/cmake)
for all three Windows ZIPs.

* `sherpa-onnx-c-api.dll` and `sherpa-onnx-cxx-api.dll`: include the
  [Apache 2.0 license](https://github.com/k2-fsa/sherpa-onnx/blob/v2.0.3/LICENSE).
  Preserve applicable attribution and any upstream NOTICE material under
  section 4. Mark changed files prominently if modifying the work.
* `onnxruntime.dll` and `onnxruntime_providers_shared.dll`: include Microsoft's
  [MIT copyright and permission notice](https://github.com/microsoft/onnxruntime/blob/v1.28.2/LICENSE)
  and review the [third-party notices](https://github.com/microsoft/onnxruntime/blob/v1.28.2/ThirdPartyNotices.txt).
  Both DLLs and Linux `libonnxruntime.a` contain version `1.28.2`. The
  [Windows](https://github.com/k2-fsa/sherpa-onnx/blob/52a0e1e979f752ffdcb383851a8c70614cb48486/cmake/onnxruntime-win-x64.cmake)
  and [Linux](https://github.com/k2-fsa/sherpa-onnx/blob/38016c6e0622e90bf417c35e8b47e0eb805af417/cmake/onnxruntime-linux-x86_64-static.cmake)
  recipes pin [third-party runtime builds](https://github.com/csukuangfj/onnxruntime-libs/releases/tag/v1.28.2).
  See the [binary comparisons](redistribution-evidence.md#onnx-runtime).
  Compare their patches and build options with Microsoft's notice list.
  `ort` 2.0.0-rc.15 is the Rust binding version.

### Embedded speech dependencies

The [collector](../scripts/native-notices.py) verifies source downloads
against SHA-256 pins from the platform recipes and their dependencies.

| Recipe input | Linux `38016c6e` | Windows `52a0e1e9` |
| --- | --- | --- |
| kaldi-decoder | 0.4.0 | 0.5.0 |
| kaldi-hmm-gmm | 1.2.1 | 1.3.5 |
| kaldi-native-fbank | 1.23.1 | 1.23.3 |
| kaldifst | 1.9.0 | 1.9.2 |
| csukuangfj/openfst | 1.8.5-2026-07-09 | 1.8.5-2026-11-21 |

These are candidate notices. Obtain the build options,
patches, header dependencies and link maps for the prebuilt libraries and
final executables before deciding which apply.

| Recipe inputs | Material to retain or check |
| --- | --- |
| Four Kaldi projects above and kaldi_native_io 1.23.2 | Apache 2.0 texts including project-specific legal preambles. The kaldifst and kaldi_native_io headers also carry identical libc++ credits and dual MIT/University of Illinois terms at the end of `basic-filebuf.h`. |
| csukuangfj/openfst | FST and FSTFar. Windows also enables lookahead and ngram in the recipe. Keep `AUTHORS`, `COPYING` and the full Apache 2.0 text. |
| simple-sentencepiece 0.7, hclust-cpp 2026-02-25 | Apache 2.0 for ssentencepiece. Preserve both BSD-2-Clause notices for its embedded Darts-clone and the separate fastcluster code used for diarization. |
| KissFFT `febd4caeed32e33ad8b2e0bb5ea77542c40f18ec` | Pair Mark Borgerding's `COPYING` with `LICENSES/BSD-3-Clause`. The latter has placeholder fields. |
| utf8proc 2.12.0 | Preserve both MIT notices and Unicode data terms in `LICENSE.md`. Check modification notices in the data and documentation. |
| PortAudio `pa_stable_v190700_20210406` | MIT. Check linked platform files for additional authors. The root license includes a template. The Linux archive includes a static library even if Kova never pulls in its objects. The [Windows recipe](https://github.com/k2-fsa/sherpa-onnx/blob/52a0e1e979f752ffdcb383851a8c70614cb48486/.github/workflows/windows-x64.yaml#L81-L89) disables PortAudio. |
| nlohmann/json 3.12.0 | MIT plus the single header's five distinct copyright lines. The llama.cpp copy matches this header byte for byte. |
| Eigen 5.0.1 | Kaldi decoder, HMM/GMM and native fbank pin this archive. Check `COPYING.README` and the MPL 2.0, Apache, BSD and MINPACK files against the headers used. |

`nm -C` shows Eigen symbols in Linux `libkaldi-decoder-core.a`. `strings`
shows Darts, fastcluster and JSON 3.12.0 in both the Linux executable and
Windows `sherpa-onnx-c-api.dll`. The DLL also names the five Kaldi source
trees and OpenFst. These checks cannot identify all linked revisions.

**Source availability remains open.** Verify [both Eigen archives and the
two ORT patches](redistribution-evidence.md#eigen-source) against the actual
third-party builds. For each distributed
MPL-covered component, make the corresponding covered source including
changes available under the MPL and tell recipients how to get it under
sections 3.1 and 3.2. Verify access and preserve notices. The collector
does not provide a source distribution.

## llama.cpp and ggml

[`kova-voice`](../crates/kova-voice/Cargo.toml) enables llama.cpp with
`orpheus`. The Windows CPU cross-build omits this feature. `Cargo.lock`
pins `llama-cpp-2` and `llama-cpp-sys-2` to 0.1.161. Include the
[vendored MIT text](https://docs.rs/crate/llama-cpp-sys-2/0.1.161/source/llama.cpp/LICENSE)
with the 2023-2026 ggml authors' copyright. The sys crate's `.cargo_vcs_info.json`
identifies [wrapper commit e7af607](https://github.com/dialai-ca/llama-cpp-rs/tree/e7af607ebd5ec2932709ef918c17cca2f9b0fce4/llama-cpp-sys-2),
whose submodule points to [llama.cpp d812350](https://github.com/ggml-org/llama.cpp/tree/d81235049384534c167caea52b85a694f6103d14).
Use the Cargo.lock-verified crate as the source for notices.

Linux release compiler dependency files (`*.o.d`) list these inputs:

* `ggml-cpu/llamafile/sgemm.cpp` carries Mozilla Foundation's MIT text.
  `ggml-cpu/ops.cpp` credits Jeffrey Quesnelle and Bowen Peng for YaRN,
  as does `ggml-cuda/rope.cu`. The collector uses the [matching MIT notice](https://github.com/jquesnelle/yarn/blob/a18e54988639030e706f6ff9db224cf74e08a65a/LICENSE).
* Keep both the xxHash BSD-2-Clause license and header notice. The copyright
  ends in 2021 in `LICENSE` and 2023 in the sources. Likewise cpp-httplib
  carries 2017 and 2026 MIT notices. Include rotate-bits MIT, the JSON
  notices above and the public domain statements for subprocess.h, SHA-1
  and SHA-256.

Check final link maps and Windows build dependencies, including generated
Vulkan shaders and CUDA kernels. Include the [Unicode notice](llama-unicode.txt)
for `src/unicode-data.cpp` alongside the collector output. See the
[table comparisons](redistribution-evidence.md#llamacpp-unicode-tables). Review wrapper
licenses separately in the Cargo index.

## CUDA 13.5.0 for Windows

[`cross/cuda.sh`](../scripts/cross/cuda.sh) selects the Windows x86_64
entries in [NVIDIA's 13.5.0 manifest](https://developer.download.nvidia.com/compute/cuda/redist/redistrib_13.5.0.json).
Both cached ZIP hashes matched that manifest and the script pins.

| Archive component | Files packaged from `target/cross-tools/cuda-13.5` |
| --- | --- |
| `cuda_cudart` 13.5.37 | `cudart64_13.dll` |
| `libcublas` 13.10.0.20 | `cublas64_13.dll`, `cublasLt64_13.dll` |

The executable imports cuBLAS, which imports cuBLASLt. Keep the runtime
DLL even when the hybrid loader hides it from the ordinary import list.
Exclude `nvblas64_13.dll`, import libraries, probes and build tools.
The native [PowerShell build](../scripts/build-windows.ps1) uses `CUDA_PATH`
and documents 12.9. Verify that installation's own files and agreement
separately. A DLL major suffix cannot identify a toolkit release.

Both ZIPs carry the same `LICENSE`, dated January 26, 2026. The
[13.5.0 EULA](https://docs.nvidia.com/cuda/archive/13.5.0/eula/index.html)
supplement sections 2.2 and 2.6, Attachment A, list Windows `cudart.dll`,
`cublas.dll` and `cublasLt.dll` and allow architecture and version suffixes.
Before using that grant:

1. Target systems with NVIDIA GPUs under section 2.1. Distribute the
   unmodified object files only with Kova, which supplies substantial
   additional functionality. Restrict access to Kova and keep the libraries
   application-local. Never offer a standalone runtime download.
2. Under sections 1.1.1, 1.1.2 and 1.2, review the terms recipients receive
   for consistency with NVIDIA's grant, restrictions and IP protections.
   Exclude NVIDIA components from Kova's MIT grant. Preserve proprietary
   notices and restrictions on reverse engineering and redistribution.
   Address user privacy, security and legal rights, enforcement and written
   notification to NVIDIA of known or suspected noncompliance.
3. Review component-specific terms under section 1.1.6 and retain applicable
   third-party notices. If distributing modified or derived SDK sample code,
   include "This software contains source code provided by NVIDIA Corporation."
   Keep the complete archive license for review. Attaching it alone cannot
   establish compliance with the distribution conditions.

## Gather and verify

Run from the build checkout with Python 3.11+ and populated caches. Choose
`linux`, `windows-cpu`, `windows-vulkan` or `windows-cuda` and a new directory.

```sh
python3 scripts/native-notices.py windows-cuda target/review/windows-cuda
```

The helper downloads the revision-specific Sherpa license, ORT texts
and 13 Linux or 12 Windows source archives.
Except for Windows CPU it also reads the cached sys `.crate` under
`.toolchain/cargo/registry/cache` and downloads the YaRN license. It checks
both CUDA archive licenses for the CUDA cross-build. It verifies SHA-256
before reading archive members and writes only notice material after all
checks pass. Recheck versions, hashes and source comment boundaries after
dependency changes. The helper does not verify binaries.

[Combine the candidates for review](third-party.md#combine-candidates-for-review).
The Windows packagers include the matching notice file when present.
Follow [updates.md](updates.md) for the package paths and Linux sidecars.
Before signing, reconcile the final DLL hashes with the pinned archives,
verify the installed result and hash the final artifacts. Review optional
engines and model downloads separately.
