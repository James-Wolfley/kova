#!/usr/bin/env bash
# Only mount a disposable source archive with explicitly staged build inputs.
set -euo pipefail
[[ $# == 2 ]] || { echo "Usage: bash scripts/linux-builder.sh app|speech|speech-download EXPORTED_TREE" >&2; exit 2; }
[[ $EUID != 0 ]] || { echo "Run with rootless Podman" >&2; exit 1; }
src=$(realpath -e "$2")
[[ -d $src/scripts && ! -e $src/.git ]] || { echo "Expected an exported source tree" >&2; exit 1; }
image=localhost/kova-builder:jammy
network=none
envs=()
case "$1" in
    speech|speech-download)
        if [[ $1 == speech-download ]]; then network=private; fi
        build=(nice -n 12 python3 -Bu scripts/linux-speech.py)
        artifact=target/speech/smoke
        ;;
    app)
        notices=target/notices/linux-vulkan/THIRD-PARTY-NOTICES.txt
        if [[ -f $src/$notices ]]; then envs+=(--env "KOVA_LINUX_NOTICES=/src/$notices"); fi
        envs+=(--env KOVA_REVIEWED_LIB_DIR=/src/.toolchain/reviewed
            --env RUSTFLAGS=--remap-path-prefix=/src=.
            --env CFLAGS=-ffile-prefix-map=/src=. --env CXXFLAGS=-ffile-prefix-map=/src=.)
        build=(./scripts/cargo build --release --locked --offline -p kova-app)
        artifact=target/release/kova
        ;;
    *) echo "Unknown Linux build mode: $1" >&2; exit 2 ;;
esac

# Container UID 0 maps to the invoking user. Give tools a generic account.
account=$(mktemp -d)
trap 'rm -rf -- "$account"' EXIT
echo 'builder:x:0:0::/build:/bin/bash' > "$account/passwd"
echo 'builder:x:0:' > "$account/group"
podman run --rm --pull=never --network="$network" --http-proxy=false \
    --cap-drop=all --security-opt=no-new-privileges --hostname builder \
    --user 0:0 --passwd=false --tmpfs /build \
    -v "$account/passwd:/etc/passwd:ro,Z" -v "$account/group:/etc/group:ro,Z" \
    -v "$src:/src:Z" -w /src \
    --env HOME=/build --env USER=builder --env LOGNAME=builder --env LANG=C.UTF-8 \
    "${envs[@]}" "$image" bash -ec '
        [[ $(getconf GNU_LIBC_VERSION) == "glibc 2.35" && $(uname -m) == x86_64 ]]
        "$@"
        if [[ $1 == ./scripts/cargo ]]; then target/release/kova --version; fi
    ' builder "${build[@]}"
python3 -B "$(dirname -- "$0")/linux_abi.py" "$src/$artifact"
