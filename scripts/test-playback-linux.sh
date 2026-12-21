#!/usr/bin/env bash
# Never expose the real audio graph, devices or home to this test.
set -euo pipefail
cd "$(dirname "$0")/.."
test_bin=$(./scripts/cargo test --locked --no-run --message-format=json \
    -p kova-voice --lib --features pipewire |
    python3 -c 'import json,sys; path, = [r["executable"] for r in map(json.loads,sys.stdin) if r.get("executable")]; print(path)')
timeout 75 bwrap --unshare-all --die-with-parent --new-session --clearenv \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib \
    --symlink usr/lib64 /lib64 --dev /dev --proc /proc --tmpfs /tmp \
    --dir /etc --dir /run/test --dir /home/test --ro-bind "$test_bin" /check \
    --setenv HOME /home/test --setenv PATH /usr/bin --setenv XDG_RUNTIME_DIR /run/test \
    --setenv KOVA_PRIVATE_AUDIO 1 bash -eu <<'BOOT'
chmod 700 /run/test
echo "test:x:$(id -u):$(id -g)::/home/test:/bin/bash" > /etc/passwd
echo "test:x:$(id -g):" > /etc/group
dbus-uuidgen > /etc/machine-id
exec dbus-run-session -- bash -eu <<'SESSION'
start_graph() {
    pipewire >/tmp/pipewire.log 2>&1 & pw=$!
    wireplumber >/tmp/wireplumber.log 2>&1 & wp=$!
    for n in {1..100}; do
        if pw-cli info 0 >/dev/null 2>&1; then return; fi
        sleep .05
    done
    return 1
}
start_graph
set -o pipefail
/check --ignored --exact playback::cadence_tests::isolated_speaker_recovery --nocapture |
    tee /tmp/result
grep -q '1 passed' /tmp/result
mic() {
    pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=virtual-mic media.class=Audio/Source/Virtual object.linger=true audio.position=[ FL FR ] }'
}
/check --ignored --exact capture_probe::isolated_microphone_recovery --nocapture >/tmp/mic-result &
probe=$!
await_marker() {
    until test -f "$1"; do
        if ! kill -0 "$probe" 2>/dev/null; then cat /tmp/mic-result; exit 1; fi
        sleep .05
    done
}
await_marker /tmp/add-mic
mic
await_marker /tmp/restart-graph
kill "$wp" "$pw"
wait "$wp" || :
wait "$pw" || :
touch /tmp/graph-down
await_marker /tmp/replace-graph
start_graph
mic
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=virtual-out media.class=Audio/Sink object.linger=true audio.position=[ FL FR ] }'
wait "$probe" || { cat /tmp/mic-result; exit 1; }
cat /tmp/mic-result
grep -q '1 passed' /tmp/mic-result
SESSION
BOOT
