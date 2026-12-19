# Kova on Windows x64

Extract the entire archive to a permanent folder your account can write to.
Keep the DLLs beside `kova.exe`. Kova needs write access there to update itself.
Windows builds currently lack a publisher signature. [Check the ZIP](alpha.md#windows-x64)
before extraction. If SmartScreen offers
**More info → Run anyway**, that choice applies to this launch. If Smart App
Control or an administrator blocks the app, leave those protections enabled.
Kova cannot guarantee installation on those systems.
After installation, **System → Updates** can automatically install releases
with a valid Kova signature. See [updates and rollback](updates.md).
Install Microsoft's Visual C++ 2015–2022 x64 Redistributable if the runtime is missing.
Run `kova.exe` to open the control panel. In Brain settings, choose **Managed by Kova**
to install a private copy of OpenCode or pair an existing server. For offline setup,
choose **Use local file** and supply the [pinned baseline ZIP or EXE](opencode-brain-and-workers.md#managed-runtime-on-linux-and-windows).
Use the model installer for local recognition and Kokoro speech. Allow desktop
apps microphone access in Windows privacy settings.

Use **Voice → Voice preview** to listen to a sample or check speed silently.
To stop Kova completely, choose **Quit Kova** at the bottom of the sidebar.

`service enable` adds the current executable to the current user's Run key.
`service disable` removes that entry. The daemon runs in your desktop session.
Closing the panel leaves it running. Stop it before replacing the executable.
Settings live under `%APPDATA%\kova`, with models, state and `daemon.log` under
`%LOCALAPPDATA%\kova`. The log is append-only.

The package uses WASAPI shared mode with floating-point endpoints, including
speaker loopback. PipeWire echo cancellation and the Linux tray icon are
Linux-only. Some applications return a blank image for window capture.

## Speech and graphics requirements

Kova needs the Vulkan loader to start. Install the latest graphics driver for your card.
Dictation and Kokoro run on the CPU. Orpheus can use a Vulkan GPU.

If llama.cpp fails to load the model, Kova retries with 14 GPU layers and
then zero. If the attention cache fails to initialize, Kova also tries
keeping it in system memory. These retries keep your selected model.

VRAM helps estimate which models fit. To check playback speed, try a few
sentences on your device. If synthesis struggles to keep up, Kova may buffer
more audio before speaking to reduce pauses. Try Kokoro on CPU if the wait
is too long.

## Optional Fish S2 engine

Kova can launch the Fish S2 Vulkan helper.
The ZIP includes `install-tts-engines.py`.
It downloads source only when invoked, checks the pinned Git commit and
its ggml submodule, builds with static ggml, and probes the x64 EXE's help
output with only System32 on PATH before replacing the installed helper.
The printed SHA256 identifies your local build. A successful probe confirms
startup and required options. Test inference separately below.

Install Git for Windows, Python 3.10+, CMake, Ninja, Visual Studio 2022 C++
Build Tools with the Windows SDK, a recent Vulkan SDK with `glslc`, and a
Vulkan graphics driver. Open an x64 VS developer PowerShell in the extracted
folder. Stop Kova before installing. Use a short writable TEMP path if MSVC
reports long paths.

```powershell
.\kova.exe service stop
```

### Optional Fish integration: Built with Fish Audio

Review the [Fish Audio Research License](https://github.com/rodrigomatta/s2.cpp/blob/2c33261938da1a41d713768b1b391b4d368d7d2c/LICENSE.md)
before downloading either [s2.cpp](https://github.com/rodrigomatta/s2.cpp#license)
or the [weights and tokenizer](https://huggingface.co/rodrigomt/s2-pro-gguf/blob/main/LICENSE.md).
It covers the engine source too. Commercial use requires a separate written
license. Review section IV before distributing anything that uses Fish,
including the license-copy, Notice and attribution requirements.
Kova's MIT license does not extend to these files. Keep the helper,
weights, tokenizer and voice recordings out of Kova release archives.
Only if you accept the terms, run:

```powershell
python .\install-tts-engines.py s2 --accept-fish-license
```

Manually copy `tokenizer.json` and one GGUF from the [pinned file list](https://huggingface.co/rodrigomt/s2-pro-gguf/tree/a7320690b5585b03b20ed6484b55926f3015f48d)
to the directory shown in Voice. Create it if needed.
The following example uses Q4_K_M. Fish uses the user data folder
`%LOCALAPPDATA%\kova` or `KOVA_DATA_DIR` if set. Kova checks `bin\s2.exe`
before absolute PATH entries. The model catalog checks pinned file lengths
under `models\fish-s2`.
Length checks detect truncation but cannot authenticate copied weights.

### Verify on Windows hardware

1. Restart Kova. Save two distinct authorized reference clips with accurate
   transcripts in Voice. To move saved voices, copy each JSON and matching
   same-stem WAV together under `voices` or `voices\presets`.
2. Stop Kova to free GPU memory. Check that the desired models report
   `installed: true` and `missing: []`. Check both reference IDs appear
   in the voice list. Voice listing also works before model installation.

```powershell
.\kova.exe service stop
.\kova.exe tts models --json
.\kova.exe tts voices --model fish_s2_q4_k_m --json
$a = Read-Host "First saved voice ID"
$b = Read-Host "Second saved voice ID"
.\kova.exe tts generate --model fish_s2_q4_k_m --voice $a --text "The train arrives at noon." --output first.wav
.\kova.exe tts generate --model fish_s2_q4_k_m --voice $b --text "The train arrives at noon." --output second.wav
```

3. Listen to both WAVs. With the smoke scripts described below, use the
   original ZIP and its trusted digest. Omit any uninstalled models.

```powershell
$digest = Read-Host "ZIP SHA256 from the build host"
python scripts\cross\smoke.py kova-windows-x64-vulkan.zip $digest fish_s2_q4_k_m --reference $a --reference $b
```

4. Expect three non-silent 24 kHz mono WAV renders per model, alternating
   A/B/A between references. Check GPU activity and dedicated memory in Task
   Manager during synthesis. Confirm the helper process exits afterward.
   Restart Kova and use Test voice with each reference on the chosen output
   device. The automated check measures timing and format. Verify speaker
   identity and audible playback by ear.

## Build

Use x64 Windows, PowerShell, rustup and Visual Studio C++ Build Tools with
the Windows SDK, Ninja, libclang and the Vulkan SDK. Set `VULKAN_SDK` to the SDK root.
From an x64 developer shell in the repository root, run:

```powershell
pwsh -File .\scripts\build-windows.ps1
pwsh -File .\scripts\test-windows-package.ps1
```

The build script verifies the sherpa-onnx 2.0.3 archive, links its ONNX Runtime
1.28.2 import library and creates `target\windows-vulkan\kova-x64.zip`.
The local test starts a daemon in temporary directories and checks IPC,
managed runtime status, mute and shutdown. Pass `-Exe` to test another
unpacked package.

Check that `.\kova.exe tts models` runs from the extracted directory, then
use **Voice → Test voice** to check playback on the selected device.

## Cross-compile on x86-64 Linux

Use the repository Rust toolchain with `clang-cl`, `llvm-lib`, `lld-link`,
`llvm-readobj`, Python 3, curl, tar, gzip, bzip2 and flock. Review the
[Microsoft license](https://go.microsoft.com/fwlink/?LinkId=2086102) first.
Only set `XWIN_ACCEPT_LICENSE=1` if you accept it.

Also install Clang and libclang, `llvm-dlltool`, `llvm-rc`,
`llvm-mt`, CMake, Ninja, `glslc`, Vulkan-Headers and SPIRV-Headers. Linux
builds the shader generator and compiles the shaders. Windows loads Vulkan
from the installed graphics driver. The build host needs no GPU.

```bash
XWIN_ACCEPT_LICENSE=1 ./scripts/cross-windows.sh
sha256sum target/packages/kova-windows-x64-vulkan.zip
```

The first build caches the Windows SDK, CRT and Sherpa under `target/cross-tools`.
Subsequent builds can run `./scripts/cross-windows.sh` without the license flag.

### Test on Windows

To check a trusted ZIP on Windows, copy `scripts/bench-voice.py` and
`scripts/cross/smoke.py` with their relative paths intact. Install the model
first, then run this with the digest from the build host:

```powershell
$digest = Read-Host "SHA256 from the build host"
python scripts\cross\smoke.py kova-windows-x64-vulkan.zip $digest kokoro
python scripts\cross\smoke.py kova-windows-x64-vulkan.zip $digest orpheus
```

The check extracts into a temporary directory, restricts `PATH` to System32,
and validates three silent renders per model. It uses temporary settings and
reads models from `%LOCALAPPDATA%\kova\models`. Pass `--data` to select another
data directory.
