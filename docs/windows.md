# Kova on Windows x64

Extract the entire archive to a permanent folder. Keep the DLLs beside `kova.exe`.
Install Microsoft's Visual C++ 2015–2022 x64 Redistributable if the runtime is missing.
Run `kova.exe` to open the control panel. Pair an OpenCode server and use the
model installer for local recognition and Kokoro speech. Windows requires a
paired server. Kova can install and supervise OpenCode only on Linux. Allow desktop apps
microphone access in Windows privacy settings.

```powershell
.\kova.exe chat
.\kova.exe ctl status --json
.\kova.exe ctl listen-now
.\kova.exe ctl say "What is running?"
.\kova.exe service logs -n 50
.\kova.exe service stop
```

`service enable` adds the current executable to the current user's Run key.
`service disable` removes that entry. The daemon runs in your desktop session.
Closing the panel leaves it running. Stop it before replacing the executable.
Settings live under `%APPDATA%\kova`, with models, state and `daemon.log` under
`%LOCALAPPDATA%\kova`. The log is append-only.

The package uses WASAPI shared mode with floating-point endpoints, including
speaker loopback. PipeWire echo cancellation and the Linux tray icon are
Linux-only. Some applications return a blank image for window capture.

## Choosing a speech build

For Orpheus and Maya1, install a current graphics driver with Vulkan support.

- GeForce GTX 10 series: use the Vulkan package. Pascal falls below the
  CUDA package's minimum compute capability of 7.5.
- GeForce RTX 20 series and newer: choose CUDA with a compatible NVIDIA driver.
  The package includes native `sm_75` kernels for Turing.
- AMD Radeon RX 6000 series and newer: choose Vulkan.

The CUDA build checks whether the driver can load its kernels on each GPU.
If that check fails, the same card can still run through Vulkan. If Windows
cannot start the app because a CUDA DLL is missing, use the Vulkan package.

If llama.cpp fails to load the model, Kova retries with 14 GPU layers and
then zero. If the attention cache fails to initialize, Kova also tries
keeping it in system memory. These retries keep your selected model.

VRAM helps estimate which models fit. To check playback speed, try a few
sentences on your device. If synthesis struggles to keep up, Kova may buffer
more audio before speaking to reduce pauses. Try Kokoro on CPU if the wait
is too long. External Fish and Qwen helpers require separate compatible
Windows binaries.

## Build

Use x64 Windows, PowerShell, rustup and Visual Studio C++ Build Tools with
the Windows SDK. From the repository root run:

```powershell
pwsh -File .\scripts\build-windows.ps1
```

The script verifies the sherpa-onnx 2.0.3 archive, links its ONNX Runtime
1.28.2 import library and creates `target\windows\kova-x64.zip`.

For GPU builds, start an x64 Visual Studio developer shell with Ninja,
libclang and the Vulkan SDK on the build machine. Set `VULKAN_SDK` to the SDK
root. For NVIDIA, also set `CUDA_PATH` to the CUDA 12.9 toolkit root.

```powershell
pwsh -File .\scripts\build-windows.ps1 -Backend Vulkan
pwsh -File .\scripts\build-windows.ps1 -Backend Cuda
```

Both Windows build scripts default to `CMAKE_CUDA_ARCHITECTURES='75-real;80'`.
They embed native CUDA kernels for compute capabilities 7.5 and 8.0. The
8.0 kernels also run on 8.6 and 8.9 GPUs through NVIDIA binary compatibility.
For newer GPU generations, the driver can compile the included compute 8.0
PTX on first use. This requires a driver that supports the toolkit's PTX
version and may add startup time. Use the Vulkan build for older GPUs.

To target specific GPUs, set `$env:CMAKE_CUDA_ARCHITECTURES = '86-real;89'`
before running the PowerShell script. A bare number includes native code and
PTX. `-real` requests native code only. When switching from an older script
that targeted one GPU, use a clean CUDA build directory to avoid stale objects.

The archives are in `target\windows-vulkan` and `target\windows-cuda`.
Keep each build in its own directory. The CUDA archive includes the
CUDA runtime and cuBLAS libraries. The graphics driver provides Vulkan.
Check that `.\kova.exe tts models` runs from the extracted directory, then
use **Voice → Test voice** to check playback on the selected device.

## Cross-compile on x86-64 Linux

Use the repository Rust toolchain with `clang-cl`, `llvm-lib`, `lld-link`,
`llvm-readobj`, Python 3, curl, tar, gzip, bzip2 and flock. Review the
[Microsoft license](https://go.microsoft.com/fwlink/?LinkId=2086102) first.
Only set `XWIN_ACCEPT_LICENSE=1` if you accept it.

```bash
XWIN_ACCEPT_LICENSE=1 ./scripts/cross-windows.sh
sha256sum target/packages/kova-windows-x64-cpu.zip
```

The first build caches the Windows SDK, CRT and Sherpa under `target/cross-tools`.
Subsequent builds can run `./scripts/cross-windows.sh` without the license flag.
The default CPU build includes Kokoro.

For Orpheus and Maya1, install Clang and libclang, `llvm-dlltool`, `llvm-rc`,
`llvm-mt`, CMake, Ninja, `glslc`, Vulkan-Headers and SPIRV-Headers. Linux
builds the shader generator and compiles the shaders. Windows loads Vulkan
from the installed graphics driver. The build host needs no GPU.

```bash
CROSS_BACKEND=vulkan ./scripts/cross-windows.sh
sha256sum target/packages/kova-windows-x64-vulkan.zip
```

Build one backend at a time or assign each a separate `CARGO_TARGET_DIR`.
They share the same release executable path before packaging.

### CUDA on Linux for Windows

The CUDA build also includes Vulkan. Use the Vulkan prerequisites above, `unzip`, Clang
with the NVPTX target and a Linux CUDA toolkit. The tested versions were
Clang 23.1.7 and CUDA 13.5. Clang warns that its official support ends at
CUDA 13.2. Set `KOVA_CUDA_ROOT` if the toolkit is outside
`/opt/cuda`. The Linux host needs neither Windows nor an NVIDIA GPU.

```bash
CROSS_BACKEND=cuda ./scripts/cross-windows.sh
sha256sum target/packages/kova-windows-x64-cuda.zip
```

The cross-build accepts semicolon-separated numeric targets with optional
`-real` suffixes. For example, `CMAKE_CUDA_ARCHITECTURES='86-real;89' CROSS_BACKEND=cuda ./scripts/cross-windows.sh`
builds for 8.6 and 8.9 with forward PTX for 8.9. Clang supplies
`__CUDA_ARCH_LIST__` so ggml can limit kernel selection to compiled features.

The build uses Linux Clang and NVIDIA tools to embed device code in Windows
objects. It verifies the Windows CUDA runtime and cuBLAS downloads against
pinned SHA-256 digests. Keep the packaged DLLs together on the target machine
and install a compatible NVIDIA driver. Recheck `scripts/cross/cuda.cmake`, the CUDA
compatibility headers and `cuda-rustc.sh` when updating llama.cpp or Clang.

For a smaller compiler check, run `bash scripts/cross/cuda.sh probe` with
GNU `objcopy` available. This checks the Windows imports, native kernels and
requested PTX for the same `CMAKE_CUDA_ARCHITECTURES` setting. To
execute it, copy `probe.exe` and `cudart64_13.dll` from
`target/cross-tools/cuda-probe` to Windows and run `.\probe.exe`.
Exit code zero means the GPU incremented 41 to 42.

### Test on Windows

To check a trusted ZIP on Windows, copy `scripts/bench-voice.py` and
`scripts/cross/smoke.py` with their relative paths intact. Install the model
first, then run this with the digest from the build host:

```powershell
$digest = Read-Host "SHA256 from the build host"
python scripts\cross\smoke.py kova-windows-x64-cpu.zip $digest kokoro
# For the Vulkan ZIP, use its own digest.
$digest = Read-Host "Vulkan ZIP SHA256"
python scripts\cross\smoke.py kova-windows-x64-vulkan.zip $digest orpheus maya1_q8
$digest = Read-Host "CUDA ZIP SHA256"
python scripts\cross\smoke.py kova-windows-x64-cuda.zip $digest orpheus maya1_q8
```

The check extracts into a temporary directory, restricts `PATH` to System32,
and validates three silent renders per model. It uses temporary settings and
reads models from `%LOCALAPPDATA%\kova\models`. Pass `--data` to select another
data directory.
