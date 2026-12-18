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

## Collect Rust license and notice texts

Run `scripts/notices.py` for the same build. It uses the index's offline
dependency graph, verifies cached `.crate` archives against `Cargo.lock`
and reads Rune files from the pinned Git commit. It collects conventional
license, copyright, NOTICE and font files recursively. Identical texts share
a numbered reference. Some archives include notices for optional code or
test assets. Check which ones apply to the download.

```sh
python3 scripts/notices.py linux --draft > target/linux-notices-draft.txt
```

The default command withholds output if it detects missing texts. `--draft`
allows a marked copy for review. Both modes scan the complete text with
`scripts/public-scan.py` before printing. Pass repeated `--forbid` and
`--build-root` arguments for additional private identifiers and build paths.
Check the exit status. Shell redirection can leave an empty file on failure.

For each reported gap, put the exact reviewed UTF-8 text in
`target/notice-inputs/NAME-VERSION.txt`. Include upstream copyright lines.
The current cache lacks the following files. The links use the repository
revisions recorded in each crate's `.cargo_vcs_info.json`:

* `taffy-0.15.1.txt`: [Taffy's MIT license](https://github.com/DioxusLabs/taffy/tree/0064bd54cbe38bf1d8bcd6ec6ab0704d45fb048a).
* `thrift-0.17.0.txt`: [Apache Thrift's NOTICE](https://github.com/apache/thrift/tree/60655d2de79e973b89fab52af82f9628d4843b0f).
* Linux only, `cookie-factory-0.3.3.txt`: [cookie-factory's MIT license](https://github.com/rust-bakery/cookie-factory/tree/d36b805dbd7dd65f2df947235c5bcc573afe2c76).

```sh
python3 scripts/notices.py linux --supplements target/notice-inputs > target/linux-notices.txt
```

Review all `REVIEW` entries in the index. The collector uses filenames and
length to flag likely gaps. It cannot validate supplements or identify
every source header or missing NOTICE. `Standard/Apache-2.0` and
`Standard/BSL-1.0` reference known copies of those terms by SHA-256 from
the build graph when a crate omits them. Verify upstream notices separately,
resolve `OR` choices and satisfy every `AND` term. Check Rune's component
licenses and assets against the pinned checkout.

For MPL-2.0 components such as `option-ext`, verify that recipients can
obtain the covered source at the versioned download URL in the notices.
If the build used changes, provide that exact source and update the link.
Hold the download until these checks and the native review below are complete.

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

## Combine candidates for review

Use the same checkout and cache as the build. Save the three supplements
above as exact upstream bytes from `LICENSE`, `NOTICE` and `LICENSES/MIT.txt`,
respectively. Gather the [native inputs](native-notices.md#gather-and-verify)
once per variant into new directories. For example, in Bash:

```bash
set -e
python3 scripts/mpl-sources.py
for build in linux windows-vulkan; do
  python3 scripts/native-notices.py "$build" "target/review/$build"
done
```

The following step runs offline. Use the actual initial cross-build ZIPs.
Adjust the ZIP directory for builds under `target/packages`.

```bash
set -e
python3 scripts/combine-notices.py linux --native target/review/linux > target/review/linux-vulkan.txt
for backend in vulkan; do
  build="windows-$backend"
  python3 scripts/combine-notices.py "$build" --native "target/review/$build" \
    --native-checksums target/native/windows/SHA256SUMS \
    --zip "target/public/$build/kova-windows-x64-$backend.zip" > "target/review/$build.txt"
done
```

The combiner includes [model agreements and credits](model-licenses.md)
and the versioned [MPL source notice](mpl-sources.md). It regenerates the index and Rust texts, checks supplement and
Windows DLL hashes and verifies the complete native directory against a
per-variant SHA-256. For builds with llama.cpp it verifies and includes
the [Unicode notice](llama-unicode.txt). It appends native files in filename order, checks the
16 MiB limit and scans the result with the same privacy options as `notices.py`.
Recheck pins against upstream sources after dependency or collector changes.
The ZIP name selects the expected variant. For development ZIPs made
with the upstream DLLs, omit `--native-checksums` to check their pinned
hashes. Check the executable and build flags separately.
Keep `target/native/windows/SHA256SUMS` with the build records. Release
staging checks each packaged DLL against this inventory before signing.

Keep candidates out of `target/notices` until review is complete. Resolve
the index flags, reconcile the native inventory, supply any additional
notices and source links, then scan the edited texts again. Follow the
[packaging steps](updates.md) for the reviewed files and Kova license.
Recheck the final DLLs and installed texts before hashing.

## Separate downloads

Keep model weights, voice packs, OpenCode and optional TTS executables out
of the Kova archive. Check the exact upstream terms before mirroring any of
them. The model catalog is in `crates/kova-core/src/models.rs`.

* [openWakeWord pretrained models](https://github.com/dscripka/openWakeWord#license)
  use CC BY-NC-SA 4.0.
* [Fish S2 Pro](https://huggingface.co/fishaudio/s2-pro) and
  [s2.cpp](https://github.com/rodrigomatta/s2.cpp) use the Fish Audio Research
  License. Commercial use requires separate permission.
* Review Kokoro, Orpheus, SNAC, speech recognition and speaker
  models individually, including conversion and voice data terms.
