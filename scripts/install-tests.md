# Installation checks

Run from the repository root on a Linux build machine with Bubblewrap,
Python 3, D-Bus, PipeWire, its WebRTC plugin and tools, and WirePlumber.
Use a standalone OpenCode 2.6.x executable and a cache containing `kws/`,
`parakeet/`, `silero_vad.onnx`, `snac.onnx` and `orpheus-3b-q4_k_m.gguf`.

```sh
python3 scripts/test-install-linux.py --models "$CACHE" --opencode "$CLI"
```

The script builds Kova locally. Each case gets a new home, network namespace,
virtual audio devices and private D-Bus. The cache and CLI are read-only.
Use `--case portable` to run just the relocation test or `--case pairing`
for isolated local pairing, Rune discovery and reconnection. The runner supplies
setup choices, drives Rune buttons and forwards completion requests to the
daemon. It uses a systemctl stub and supplies sample inventory if the private
server has no models. It cannot test public downloads or provider sign-in.

For Windows, build the ZIP with `scripts/cross-windows.sh` and build the test
executable in a subshell using the same reviewed native libraries:

```sh
(
  source scripts/cross/base.sh
  source scripts/cross/vulkan.sh
  ./scripts/cargo test --no-run --release --locked --target "$CROSS_TARGET" \
    -p kova-app --no-default-features --features ui,windows-voice
)
```

Copy the ZIP, the reported test executable and `test-install-windows.ps1` to
the Windows test machine. Use the ZIP hash recorded on the build machine.

```powershell
.\test-install-windows.ps1 -Zip $zip -Tests $testExe -Sha256 $hash
```

The script extracts the ZIP into a temporary directory and sets private Kova
paths and mute state. It tests the three wizard routes headlessly, then sends
the dictation finish request to the packaged daemon and checks a restart.
The test shares the Windows session. It leaves startup registration and
shortcuts alone. A second daemon cannot bind an occupied MCP port.
