"""Exercise setup in disposable Linux namespaces with cached models and a private OpenCode."""
import argparse
import json
import subprocess
from pathlib import Path

CASES = ("default", "custom", "portable", "service", "fresh", "reuse", "erase",
         "retry", "cancel", "occupied", "changed", "zip", "folder", "assistant", "both", "orpheus",
         "pairing")
BOOT = r"""
set -eu
mkdir -p "$HOME" /run/test /tmp /bin-test
chmod 700 /run/test
echo "test:x:$(id -u):$(id -g)::/home/test:/bin/bash" > /etc/passwd
echo "test:x:$(id -g):" > /etc/group
dbus-uuidgen > /etc/machine-id
exec dbus-run-session -- bash -eu <<'SESSION'
if [[ $KOVA_INSTALL_CASE == pairing ]]; then
    export KOVA_TEST_ISOLATED_SERVICE=1
    version=$(opencode --version)
    cli="$HOME/.local/share/rune-opencode.stable/cli/${version##*v}-test/opencode-cli"
    mkdir -p "$(dirname "$cli")"
    cp /opt/opencode "$cli"
    mkdir /home/pair
    HOME=/home/pair /work/check --ignored isolated_local_pairing | grep '1 passed'
    HOME=/home/pair opencode service stop
    "$cli" service start
    for test in desktop_discovery_uses_running_cli_without_pairing paired_install_retry_keeps_one_connection; do
        result=$(/work/check --ignored "$test") || { echo "$result"; exit 1; }
        grep '1 passed' <<<"$result"
    done
    exit 0
fi
cat > /bin-test/systemctl <<'SH'
#!/bin/sh
case "$2" in
  is-enabled) test -f /tmp/enabled;;
  is-active) test -f /tmp/started;;
  enable) touch /tmp/enabled; test ! -f /tmp/fail-login;;
  disable) rm -f /tmp/enabled;;
  start) touch /tmp/started
    "$HOME/.local/bin/kova" daemon </dev/null >/tmp/service.log 2>&1 & ;;
  show-environment|daemon-reload) exit 0;;
  *) exit 1;;
esac
SH
chmod 755 /bin-test/systemctl
pipewire > /tmp/audio.log 2>&1 &
wireplumber >> /tmp/audio.log 2>&1 &
for n in {1..100}; do
    if pw-cli info 0 >/dev/null 2>&1; then break; fi
    sleep .05
done
for class in Audio/Sink Audio/Source/Virtual; do
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=virtual-${class##*/} media.class=$class object.linger=true audio.position=[ FL FR ] }"
done
/work/check --exact ui::onboarding::sandbox::install_workflow --ignored --nocapture
for n in {1..100}; do
    if ! /work/kova ctl status --json >/dev/null 2>&1; then break; fi
    sleep .05
done
python - <<'PY'
import json, os, pathlib, subprocess, time
home = pathlib.Path.home()
case = os.environ["KOVA_INSTALL_CASE"]
app = home / ".local/bin/kova"
if case == "custom":
    app = home / "My App/kova"
if case == "portable":
    moved = home / "Moved copy"
    moved.mkdir()
    pathlib.Path("/work/KovaData").rename(moved / "KovaData")
    app = moved / "kova"
    # Portable paths are resolved from the real executable.
    import shutil
    shutil.copy2("/work/kova", app)
    assert subprocess.run([app, "service", "enable"], capture_output=True).returncode != 0
with subprocess.Popen([app, "daemon"], stdin=subprocess.PIPE, env=dict(os.environ, KOVA_WINDOW_PIPE="1"),
                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as daemon:
    try:
        deadline = time.monotonic() + 12
        while True:
            result = subprocess.run([app, "ctl", "status", "--json"], capture_output=True, timeout=5)
            if result.returncode == 0:
                break
            if daemon.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError("Restart failed")
            time.sleep(.1)
        cfg = json.loads(result.stdout)["config"]
        assert not cfg["panel"]["setup_pending"]
        assert cfg["ambient"]["gate_backend"] == "open_code"
        assert cfg["ambient"]["verify_wake_voice"] is False
        assert cfg["voice"]["cue_enabled"] == (case != "reuse")
        assert cfg["voice"]["echo_cancel"] == (case != "reuse")
        if case == "portable":
            assert cfg["tts"]["models_dir"] == str(moved / "KovaData/data/models")
            assert not (home / ".config/kova").exists()
    finally:
        daemon.stdin.close()
        if case == "service":
            try:
                daemon.wait(timeout=1)
            except subprocess.TimeoutExpired:
                subprocess.run([app, "ctl", "quit"], check=True, capture_output=True, timeout=5)
            else:
                raise RuntimeError("Closing the setup window stopped background Kova")
        assert daemon.wait(timeout=10) == 0
PY
SESSION
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--models", type=Path, required=True, help="Kova listening model cache")
    parser.add_argument("--opencode", type=Path, required=True, help="compatible standalone CLI")
    parser.add_argument("--case", choices=CASES, action="append")
    parser.add_argument("--debug", action="store_true", help="Use the development binary")
    args = parser.parse_args()
    cargo = ["./scripts/cargo"]
    flags = ["--locked", "-p", "kova-app"]
    profile = "debug" if args.debug else "release"
    subprocess.run(cargo + ["build", *([] if args.debug else ["--release"]), *flags], check=True)
    artifacts = subprocess.check_output(cargo + [
        "test", "--no-run", "--message-format=json", *flags], text=True)
    test, = [obj["executable"] for obj in map(json.loads, artifacts.splitlines())
             if obj.get("executable")]
    for case in args.case or CASES:
        print("Installing:", case, flush=True)
        cmd = ["bwrap", "--unshare-all", "--die-with-parent", "--new-session",
               "--clearenv", "--ro-bind", "/usr", "/usr", "--dev", "/dev", "--proc", "/proc",
               "--tmpfs", "/tmp", "--dir", "/etc", "--dir", "/run/test", "--dir", "/home/test",
               "--chdir", "/work", "--ro-bind", test, "/work/check",
               "--ro-bind", f"target/{profile}/kova", "/work/kova",
               "--ro-bind", str(args.opencode.resolve()), "/opt/opencode",
               "--ro-bind", str(args.models.resolve()), "/models"]
        for name in ("bin", "lib", "lib64"):
            cmd.extend(["--symlink", "usr/" + name, "/" + name])
        for name in ("fonts", "ld.so.cache", "localtime"):
            cmd.extend(["--ro-bind-try", "/etc/" + name, "/etc/" + name])
        for key, value in dict(HOME="/home/test", PATH="/bin-test:/opt:/usr/bin",
                               XDG_RUNTIME_DIR="/run/test", KOVA_INSTALL_CASE=case,
                               OPENCODE_DISABLE_AUTOUPDATE="true", OPENCODE_DISABLE_MODELS_FETCH="true").items():
            cmd.extend(["--setenv", key, value])
        result = subprocess.run(cmd + ["bash", "-c", BOOT],
                                capture_output=True, text=True, timeout=110)
        if result.returncode or "1 passed" not in result.stdout:
            raise SystemExit(result.stdout[-2000:] + result.stderr[-1500:])
        print("Passed:", case)


if __name__ == "__main__":
    main()
