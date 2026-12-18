# Third-party notices for manual downloads

Kova's own source is MIT. Include the Kova MIT license with each download.
Dependencies, native libraries and downloaded models retain their own terms.

## Prepare the attribution index

Use Python 3.11+ on Linux at the release commit with the build's Cargo cache
populated. Run one command per build. For Windows, pass the actual ZIP.

```sh
python3 scripts/third-party.py linux > target/linux-attribution.md
python3 scripts/third-party.py windows-cpu --zip target/packages/kova-windows-x64-cpu.zip > target/windows-cpu-attribution.md
```

Use `windows-vulkan` or `windows-cuda` with the matching ZIP for GPU builds.
The script reads locked, offline Cargo metadata for the x64 build and follows
normal and build dependencies of `kova-app`. It excludes dev-only edges.
Cargo can include extra feature dependencies and build tools. The index
cannot identify everything linked into an executable.

Review `REVIEW` entries, Rune's pinned source and component licenses, and
any nested notices. Resolve `OR` choices and satisfy every `AND` term.
For MPL-2.0 components such as `option-ext`, provide the corresponding
covered source or tell recipients where to obtain it, including any changes.
Collect required copyright, license and NOTICE texts in `THIRD-PARTY-NOTICES.txt`.
Preserve upstream attribution. The index alone does not satisfy these terms.

## Check the files being distributed

* Linux and Windows: check native code bundled by build scripts, including
  SQLite, llama.cpp/ggml where enabled, and compiled assets such as fonts.
  Check the static Linux sherpa-onnx and ONNX Runtime archives separately.
* Windows: match the DLL hashes in the index to the build inputs. Include
  [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) and
  [ONNX Runtime](https://github.com/microsoft/onnxruntime) licenses and
  third-party notices for the exact builds used. The ZIP check covers DLLs only.
* CUDA: verify `cudart`, `cublas` and `cublasLt` against the installed
  toolkit version's [NVIDIA redistribution terms](https://docs.nvidia.com/cuda/eula/).
  Hold the CUDA download until its conditions are met.
* Keep the Microsoft Visual C++ runtime and GPU drivers as system prerequisites.
  SDK acceptance for building does not grant blanket redistribution rights.

Manually include the reviewed index, notices and Kova license before hashing
the final archive. Check the final contents. Packaging scripts do not add
these files automatically.

## Separate downloads

Keep model weights, voice packs, OpenCode and optional TTS executables out
of the Kova archive. Check the exact upstream terms before mirroring any of
them. The model catalog is in `crates/kova-core/src/models.rs`.

* [openWakeWord pretrained models](https://github.com/dscripka/openWakeWord#license)
  use CC BY-NC-SA 4.0.
* [Fish S2 Pro](https://huggingface.co/fishaudio/s2-pro) and
  [s2.cpp](https://github.com/rodrigomatta/s2.cpp) use the Fish Audio Research
  License. Commercial use requires separate permission.
* Review Qwen, Kokoro, Orpheus, Maya, SNAC, speech recognition and speaker
  models individually, including conversion and voice data terms.
