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
Use `--case service` to check delayed login registration, rollback after a
partial registration failure, retry, both login toggles and background
survival after closing the window.

Run `bash scripts/test-playback-linux.sh` to disconnect and replace a virtual
speaker in a private PipeWire session. It checks that Kova cancels playback,
discards cues queued while offline and sends new sound to the replacement.
It also restarts the private PipeWire server during microphone capture and
checks that frames resume on the same channel. It needs no models or OpenCode account.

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
cannot bypass setup, even after restarting the daemon. Closing the test
window's lifetime pipe must stop the unfinished setup daemon.
The test shares the Windows session. It leaves startup registration and
shortcuts alone. A second daemon cannot bind an occupied MCP port.

## Physical Windows checks

Use a disposable Windows 10 1703+ or Windows 11 account with no other Kova
instances, personal data or active voice session. Run from the repository root.
The probes never install, launch or stop Kova, send input, capture the desktop
or save logs. Setup itself changes the test account. Only run an approved,
verified installer. Leave the machine's execution policy in place.

### Fitted overlay

Enable a test overlay toggle shortcut in Kova. Start this command with the
pointer on the HUD monitor. The probe covers that monitor's work area.

```powershell
powershell.exe -NoProfile -STA -File .\scripts\test-windows-overlay.ps1 -Interactive
```

1. Click the blue window. Verify one down and one up, then press Space.
   Check the reported scale against Windows display settings.
2. Toggle the HUD with the shortcut. On first appearance immediately click
   Dismiss once. Expect the HUD to disappear, both counts and focus losses
   to stay zero, and `focused True`. Repeat with the pointer already over
   the previous Dismiss position. A timed preview cannot prove dismissal.
3. Reopen the HUD. Click blank panel space once. Expect zero counts. Click
   just outside each straight edge in the blue margin. Expect one down/up
   pair per click, no focus losses and the HUD still visible. Skip any point
   outside the probe. Dismiss and click the former button location to verify
   the probe now receives the click.
4. Esc closes the probe. Repeat at 100% and a fractional scale such as 150%,
   including a secondary display if available. Relaunch after changing scale
   or monitor. Check placement, clipping and hit alignment by eye. Record
   scale, counts, focus losses and any skipped edges. Only probe clicks are
   counted. Confirm the button action visually.

### Installer handoff

Manually open the downloaded bootstrap. With the wizard visible, set `$stubId`
to the download's PID from Task Manager, then arm the observer before finishing.
For the default install:

```powershell
.\scripts\test-windows-handoff.ps1 -Observe -BootstrapPid $stubId `
    -InstalledExe "$env:LOCALAPPDATA\Programs\Kova\kova.exe" `
    -RuntimeDir "$env:LOCALAPPDATA\kova\runtime"
```

Finish within five minutes. Keep the panel visible and HUD hidden. The observer
checks the extracted wizard and bootstrap exit, all current-session `kova.exe`
paths, one visible non-daemon window and the daemon PID in `control.sock` twice
one second apart. It does not prove responsiveness. Confirm the panel accepts
input and setup stays closed. Check that closing the panel stops the daemon
for window-only mode and leaves it running for background mode.

Repeat with fresh profiles for both modes and portable setup. For portable,
use `KovaData\app\kova.exe` and `KovaData\run` beside the download as absolute
paths. For custom installs supply the selected executable and runtime paths.
Keep only verdicts and test PIDs when sharing results.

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
