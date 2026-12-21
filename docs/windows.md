# Kova on Windows x64

Open `kova-windows-x64.exe` to set up Kova. Choose **Installed** for a Start menu
shortcut or **Portable** to keep Kova and its `KovaData` folder together.
Choose a writable location so Kova can update itself. Setup needs internet
access for speech models and optional managed OpenCode.
Windows builds currently lack a publisher signature. [Check the download](alpha.md#windows-x64)
before opening it. If SmartScreen offers
**More info → Run anyway**, that choice applies to this launch. If Smart App
Control or an administrator blocks the app, leave those protections enabled.
Kova cannot guarantee installation on those systems.
After installation, **System → Updates** can automatically install releases
with a valid Kova signature. See [updates and rollback](updates.md).
Install Microsoft's Visual C++ 2015–2022 x64 Redistributable if the runtime is missing.
Choose how you'll use Kova and when it should run.
**Dictation only** works without an account. For the assistant, choose
**Managed by Kova** to install a private copy of OpenCode or pair an existing server.
Allow desktop apps microphone access in Windows privacy settings.
Check your devices and review the downloads and licenses. Select **Install**,
then **Continue to Kova** after verification. If you close setup early, Kova
stops the processes it started and asks you to finish setup next time.

Use **Assistant → Voice preview** to listen to a sample or check speed silently.
To stop Kova completely, choose **Quit Kova** at the bottom of the sidebar.

`service enable` adds the current executable to the current user's Run key.
`service disable` removes that entry. The daemon runs in your desktop session.
With **Only while Kova is open**, closing the panel stops Kova. With **Start
at login**, use **Quit Kova** before replacing the executable.
Settings live under `%APPDATA%\kova`, with models, state and `daemon.log` under
`%LOCALAPPDATA%\kova`. The log is append-only.

The package uses WASAPI shared mode with floating-point endpoints, including
speaker loopback. PipeWire echo cancellation is Linux-only. Some applications
return a blank image for window capture.

The notification-area icon uses the same controls as the Linux tray icon:
left-click opens Chat; right-click offers Open chat, Open control panel, Listen
now, Mute microphone, Stop responding, Pin overlay, Output mode and Quit Kova.
The icon reflects the voice phase and follows reduced-motion settings.

## Speech and graphics requirements

Kova needs the Vulkan loader to start. Install the latest graphics driver for your card.
Dictation and Kokoro run on the CPU. Orpheus can use a Vulkan GPU.
Fresh installs recommend Orpheus with at least 4 GiB of dedicated memory
on the selected Vulkan device. Otherwise Kova recommends Kokoro.

If llama.cpp fails to load the model, Kova retries with 14 GPU layers and
then zero. If the attention cache fails to initialize, Kova also tries
keeping it in system memory. These retries keep your selected model.

VRAM helps estimate which models fit. To check playback speed, try a few
sentences on your device. If synthesis struggles to keep up, Kova may buffer
more audio before speaking to reduce pauses. Try Kokoro on CPU if the wait
is too long.

## Build

Use x64 Windows, PowerShell, rustup and Visual Studio C++ Build Tools with
the Windows SDK, Ninja, libclang and the Vulkan SDK. Set `VULKAN_SDK` to the SDK root.
From an x64 developer shell in the repository root, run:

```powershell
pwsh -File .\scripts\build-windows.ps1
pwsh -File .\scripts\test-windows-package.ps1
```

The build script verifies the sherpa-onnx 2.0.3 archive, links its ONNX Runtime
1.28.2 import library and creates `kova-windows-x64.exe` and the update archive
`kova-x64.zip` under `target\windows-vulkan`.
The local test starts a daemon in temporary directories and checks IPC,
managed runtime status, mute and shutdown. Pass `-Exe` to test another
unpacked package.

Check that `.\kova.exe tts models` runs from the extracted directory, then
use **Assistant → Test voice** to check playback on the selected device.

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
sha256sum target/packages/kova-windows-x64.{exe,zip}
```

The first build caches the Windows SDK, CRT and Sherpa under `target/cross-tools`.
Subsequent builds can run `./scripts/cross-windows.sh` without the license flag.

### Test on Windows

To check a trusted ZIP on Windows, copy `scripts/bench-voice.py` and
`scripts/cross/smoke.py` with their relative paths intact. Install the model
first, then run this with the digest from the build host:

```powershell
$digest = Read-Host "SHA256 from the build host"
python scripts\cross\smoke.py kova-windows-x64.zip $digest kokoro
python scripts\cross\smoke.py kova-windows-x64.zip $digest orpheus
```

The check extracts into a temporary directory, restricts `PATH` to System32,
and validates three silent renders per model. It uses temporary settings and
reads models from `%LOCALAPPDATA%\kova\models`. Pass `--data` to select another
data directory.
