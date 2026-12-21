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
paths and mute state. It tests the three wizard routes headlessly, checks
that setup blocks background startup, and verifies that a settings update
cannot bypass setup, even after restarting the daemon.
The test shares the Windows session. It leaves startup registration and
shortcuts alone. A second daemon cannot bind an occupied MCP port.

## Uninstall and reinstall

Use a disposable copy of the app. Set `KOVA_CONFIG_DIR`, `KOVA_DATA_DIR`,
`KOVA_STATE_DIR` and `KOVA_RUNTIME_DIR` to fresh directories in a test folder
for every launch. Keep a test file outside these directories. On Linux,
also isolate `HOME` and the XDG directories. Avoid an existing portable marker.
Directory overrides skip login and desktop integration. Test those separately
in a disposable OS account with the default paths.

1. Complete Dictation setup with **Only while Kova is open**. Record the
   settings hash and installed models.
2. Open **System → Preferences → Uninstall Kova**. Review the default
   **Keep my data** option. Check the paths, uninstall and close the result.
   Verify the executable is gone and the settings hash and models match.
3. Restore only the app files. Confirm Kova opens directly in Dictation.
   Choose **Delete my Kova data**. Verify the button remains disabled
   until you acknowledge deletion. Check all paths before proceeding.
4. Close the result. Verify no test process, app files, test credentials,
   models or Windows `KovaRemove-*` helper remain. Check the outside file.
5. Restore the app files again. Complete **Start fresh**, close Kova
   and reopen it. Check that setup completed and the new models load.
