# Build the Windows voice libraries from source

Use a new short directory such as `%LOCALAPPDATA%\KovaTest\ns1`. Keep
all intermediate files there. The script assumes Visual Studio 2022
Build Tools with the x64 compiler, Windows SDK, bundled CMake and Ninja,
`KovaTest\build\git\cmd\git.exe` and `KovaTest\.venv\Scripts\python.exe`.
It uses the developer environment for its own process only. Ninja runs at
most four build jobs.

1. Generate the [MPL source package](mpl-sources.md) at the release commit.
   Copy the tarball as `mpl.tgz` and `scripts/windows-native-source.py`
   as `native.py` to the new directory. Use the digest from the trusted
   `MPL-SHA256SUMS` on the build host.
2. In that directory run
   `..\.venv\Scripts\python.exe -B native.py --mpl-sha256 DIGEST`.
   Use the same command after an interruption. Only resume your own
   trusted working directory. Use a fresh one for release verification.
3. Keep the full working directory with the release records. Copy
   `candidate` back to an isolated Linux staging directory. Run
   `python3 scripts/check-windows-native.py candidate target/cross-tools/sherpa-onnx-v2.0.3-win-x64-shared-MD-Release-lib/lib`
   against the existing reference. This checks all seven files against the
   recorded hashes and compares x64 DLL exports by name and ordinal.

The [Windows Sherpa and ORT revisions](redistribution-evidence.md) identify
the two pinned GitHub source archives. ORT's dependency recipe normally
downloads a compiled protoc on Windows. This build turns off that branch
so CMake builds protoc from the pinned Protobuf source. It uses Git to
apply dependency patches. The ORT tree in the MPL package already includes
both Eigen patches. Sherpa's checked-in `version.cc` still reports
`303ee519`. The script updates that metadata to `52a0e1e9` and the
archive timestamp in UTC, following the release script's convention.

The first ORT link reported LNK2038 for `libprotobuf-lite.lib` because
Protobuf defaulted to `/MT`. Set `protobuf_MSVC_STATIC_RUNTIME=OFF` along
with `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL`. The separate `flatc`
host tool uses `/MT` and stays in the build directory. The release compiler
flags include `/experimental:deterministic` and `/pathmap` to map `__FILE__`
diagnostics under the build directory to `C:/src`.

Sherpa's Windows CPU branch in `cmake/onnxruntime.cmake` sets the DLL
location to the import library and leaves `IMPORTED_IMPLIB` empty. The
script uses the existing DLL and import library pair for shared builds.
It keeps GPU execution disabled and uses the locally built ORT.

Both projects use the extracted MPL package as their Eigen input.
The script compares each tree with the package manifest, checks compiler
commands for the dynamic release CRT and inspects Ninja's recorded header
dependencies. The native smoke test links all three import libraries and
checks the reported versions. The provenance file records inputs and
outputs. Retain the logs and Ninja databases locally for inspection.

To exercise ORT inference, copy `scripts/check-windows-inference.cc` to
the native build directory and run these commands there in an x64 VS
developer command prompt:

```bat
set "TEMP=%CD%\tmp"
set "TMP=%TEMP%"
copy candidate\lib\onnxruntime*.dll tmp\
cl /MD /EHsc /std:c++17 /Iort/include/onnxruntime/core/session check-windows-inference.cc /Fotmp/inference.obj /Fetmp/inference.exe /link candidate/lib/onnxruntime.lib
tmp\inference.exe
```

## Isolated public build

Review the source records and compare `candidate/SHA256SUMS` with the
`outputs` section of `provenance.json`. Run `python3 scripts/public-scan.py
candidate/lib/*` and hold any candidate with private paths. Place the
reviewed `lib` and `SHA256SUMS` together in `target/native/windows/` in the
release checkout. Keep the prebuilt development cache intact.

The [public build wrapper](../scripts/public-build.md) uses
`scripts/native_inputs.py` to verify all seven copied files before linking
and packaging. Use `./scripts/public-build.sh windows vulkan` on the
verified release checkout. Test the resulting package, update the native
notices and verify source access before distribution. The evidence covers
only the newly built files.

## Verification status

The `ns1` build used MSVC 19.44.35230 x64, CMake 3.31.6-msvc6,
Ninja 1.12.1 and Git 2.56.1.windows.2. The Linux and Windows archive hashes
matched both pins in the script. MPL package SHA-256
`7a3917cff246c0768562043223a4cf4d5c2ea34d84a47a89a6380a8c778d3259`
matched on both systems. Windows verified 1,891 files in ORT's patched
Eigen tree and 1,913 in Kaldi's tree before and after compilation.
Ninja recorded 365 distinct Eigen headers for ORT and 204 for Sherpa,
including `Eigen/src/Core/RandomImpl.h` in both. The corresponding
590 and 285 C/C++ commands with Eigen include paths selected `/MD`.

The Windows test linked the three import libraries and reported ORT
`1.28.2`, Sherpa `2.0.3` and revision `52a0e1e9`. The inference test loaded
the shared provider DLL and returned `Identity(42.5) = 42.5`. The x64
exports matched the reference by name and ordinal: two for each ORT DLL,
189 for Sherpa C and 380 for Sherpa C++. All seven files passed the Linux
privacy scan and `native_inputs.py` staging. These tests do not exercise
speech recognition or the packaged Kova application.

The candidate's `SHA256SUMS` digest is
`f6025d2600209711f75f19042f40269e2a715f85919bd032f005d0cad2b5e3de`.
The local `provenance.json` digest is
`dc696a074efbaa0df27daf0de55006e4c63ffb9d9b272f96a07633a90312a04c`.
Both matched after transfer. Keep build logs private.

`python3 scripts/test_windows_native_source.py` tests the evidence checks
without a Windows host.
