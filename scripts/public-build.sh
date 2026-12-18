#!/usr/bin/env bash
# Build only committed prod sources. The outer process scans the exact bytes
# before making them available to a separate signer. No signing keys enter.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
root=$(pwd -P)
platform=${1:-}
backend=${2:-vulkan}
case "$platform-$backend" in
    linux-vulkan|linux-cuda|windows-cpu|windows-vulkan|windows-cuda) ;;
    *) echo "Usage: $0 linux|windows [vulkan|cuda|cpu (Windows only)] [--forbid STRING ...]" >&2; exit 2 ;;
esac
shift
if (($#)); then shift; fi
scan=()
while (($#)); do
    [[ $1 == --forbid && $# -ge 2 ]] || exit 2
    scan+=("--forbid=$2")
    shift 2
done
[[ $(git branch --show-current) == prod && -z $(git status --porcelain --untracked-files=no) ]] ||
    { echo "Release builds require a clean prod checkout" >&2; exit 1; }

out="$root/target/public/$platform-$backend"
mkdir -p "$out"
work=$(mktemp -d "$out/.build-XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
src="$work/src"
mkdir -p "$src/.toolchain/cargo"
git archive HEAD | tar -x -C "$src"

# Do not expose host target objects, Cargo credentials/config, .git, or $HOME.
# Copy writable caches so absolute paths used by native tools stay under /src.
tools=$(realpath "${PUBLIC_TOOLCHAIN:-.toolchain}")
for part in rustup cargo/bin cargo/git cargo/registry sherpa-onnx; do
    if [[ -d $tools/$part ]]; then
        cp -a --reflink=auto "$(realpath "$tools/$part")" "$src/.toolchain/$part"
    fi
done
if [[ $platform == windows ]]; then
    notices="target/notices/windows-$backend/THIRD-PARTY-NOTICES.txt"
    if [[ -e $notices || -L $notices ]]; then
        [[ -f $notices && ! -L $notices ]] || { echo "Invalid notices file" >&2; exit 1; }
        install -Dm644 "$notices" "$src/$notices"
    fi
    cross=$(realpath -m "${CROSS_TOOLS:-target/cross-tools}")
    scan+=(--build-root "$cross")
    if [[ -d $cross ]]; then
        mkdir -p "$src/target"
        cp -a --reflink=auto "$cross" "$src/target/cross-tools"
    fi
    artifact="target/packages/kova-windows-x64-$backend.zip"
    build=(./scripts/cross-windows.sh)
else
    artifact=target/release/kova
    build=(./scripts/cargo build --release --locked -p kova-app)
    if [[ $backend == cuda ]]; then build+=(--features kova-voice/orpheus-cuda); fi
fi

printf 'builder:x:%s:%s::/build:/bin/bash\n' "$(id -u)" "$(id -g)" > "$work/passwd"
printf 'builder:x:%s:\n' "$(id -g)" > "$work/group"
box=(bwrap --die-with-parent --unshare-user --unshare-pid --unshare-uts --hostname builder
    --proc /proc --dev /dev --tmpfs /tmp --dir /build --ro-bind /usr /usr
    --ro-bind "$work/passwd" /etc/passwd --ro-bind "$work/group" /etc/group
    --bind "$src" /src --chdir /src --clearenv
    --setenv HOME /build --setenv USER builder --setenv LOGNAME builder
    --setenv PATH /usr/local/bin:/usr/bin:/bin:/opt/cuda/bin --setenv LANG C.UTF-8
    --setenv RUSTFLAGS --remap-path-prefix=/src=.
    --setenv CFLAGS -ffile-prefix-map=/src=.
    --setenv CXXFLAGS -ffile-prefix-map=/src=.
    --setenv CFLAGS_x86_64_pc_windows_msvc /clang:-ffile-prefix-map=/src=.
    --setenv CXXFLAGS_x86_64_pc_windows_msvc /clang:-ffile-prefix-map=/src=.
    --setenv CROSS_BACKEND "$backend")
for path in /bin /sbin /lib /lib64 /opt/cuda /etc/{ld.so.cache,resolv.conf,nsswitch.conf,ssl,ca-certificates,pki}; do
    if [[ -e $path ]]; then box+=(--ro-bind "$path" "$path"); fi
done
for name in KOVA_UPDATE_URL KOVA_UPDATE_PUBLIC_KEY XWIN_ACCEPT_LICENSE CMAKE_CUDA_ARCHITECTURES; do
    if [[ -n ${!name:-} ]]; then box+=(--setenv "$name" "${!name}"); fi
done
"${box[@]}" -- "${build[@]}" >&2

python3 scripts/public-scan.py --build-root "$work" --build-root "$tools" \
    "${scan[@]}" "$src/$artifact"
mv -T "$src/$artifact" "$out/${artifact##*/}"
echo "$out/${artifact##*/}"
