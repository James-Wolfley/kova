#!/usr/bin/env bash
# Build only committed prod sources. The outer process scans the exact bytes
# before making them available to a separate signer. No signing keys enter.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
root=$(pwd -P)
platform=${1:-}
case "$platform" in
    linux|windows) ;;
    *) echo "Usage: $0 linux|windows [vulkan] [--forbid STRING ...]" >&2; exit 2 ;;
esac
shift
if [[ ${1:-} == vulkan ]]; then shift; fi
scan=()
while (($#)); do
    [[ $1 == --forbid && $# -ge 2 ]] || { echo "Public builds require Vulkan" >&2; exit 2; }
    scan+=("--forbid=$2")
    shift 2
done
[[ $(git branch --show-current) == prod && -z $(git status --porcelain --untracked-files=no) ]] ||
    { echo "Release builds require a clean prod checkout" >&2; exit 1; }

out="$root/target/public/$platform-vulkan"
mkdir -p "$out"
work=$(mktemp -d "$out/.build-XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
src="$work/src"
mkdir -p "$src/.toolchain/cargo"
git archive HEAD | tar -x -C "$src"

# Do not expose host target objects, Cargo credentials/config, .git, or $HOME.
# Copy writable caches so absolute paths used by native tools stay under /src.
tools=$(realpath "${PUBLIC_TOOLCHAIN:-.toolchain}")
for part in rustup cargo/bin cargo/git cargo/registry; do
    if [[ -d $tools/$part ]]; then
        cp -a --reflink=auto "$(realpath "$tools/$part")" "$src/.toolchain/$part"
    fi
done
native="target/native/$platform"
python3 scripts/native_inputs.py "$platform" "$native" "$src/.toolchain/reviewed"
notices="target/notices/$platform-vulkan/THIRD-PARTY-NOTICES.txt"
if [[ -e $notices || -L $notices ]]; then
    [[ -f $notices && ! -L $notices ]] || { echo "Invalid notices file" >&2; exit 1; }
    install -Dm644 "$notices" "$src/$notices"
fi
if [[ $platform == windows ]]; then
    cross=$(realpath -m "${CROSS_TOOLS:-target/cross-tools}")
    scan+=(--build-root "$cross")
    if [[ -d $cross ]]; then
        mkdir -p "$src/target"
        cp -a --reflink=auto "$cross" "$src/target/cross-tools"
    fi
    artifacts=(target/packages/kova-windows-x64.exe target/packages/kova-windows-x64.zip)
    build=(./scripts/cross-windows.sh)
else
    artifacts=(target/release/kova)
    build=(./scripts/cargo build --release --locked -p kova-app)
fi

printf 'builder:x:%s:%s::/build:/bin/bash\n' "$(id -u)" "$(id -g)" > "$work/passwd"
printf 'builder:x:%s:\n' "$(id -g)" > "$work/group"
box=(bwrap --die-with-parent --unshare-user --unshare-pid --unshare-uts --hostname builder
    --proc /proc --dev /dev --tmpfs /tmp --dir /build --ro-bind /usr /usr
    --ro-bind "$work/passwd" /etc/passwd --ro-bind "$work/group" /etc/group
    --bind "$src" /src --chdir /src --clearenv
    --setenv HOME /build --setenv USER builder --setenv LOGNAME builder
    --setenv KOVA_REVIEWED_LIB_DIR /src/.toolchain/reviewed
    --setenv PATH /usr/local/bin:/usr/bin:/bin --setenv LANG C.UTF-8
    --setenv RUSTFLAGS --remap-path-prefix=/src=.
    --setenv CFLAGS -ffile-prefix-map=/src=.
    --setenv CXXFLAGS -ffile-prefix-map=/src=.
    --setenv CFLAGS_x86_64_pc_windows_msvc /clang:-ffile-prefix-map=/src=.
    --setenv CXXFLAGS_x86_64_pc_windows_msvc /clang:-ffile-prefix-map=/src=.)
for path in /bin /sbin /lib /lib64 /etc/{ld.so.cache,resolv.conf,nsswitch.conf,ssl,ca-certificates,pki}; do
    if [[ -e $path ]]; then box+=(--ro-bind "$path" "$path"); fi
done
if [[ -n ${XWIN_ACCEPT_LICENSE:-} ]]; then
    box+=(--setenv XWIN_ACCEPT_LICENSE "$XWIN_ACCEPT_LICENSE")
fi
if [[ $platform == linux && -f $src/$notices ]]; then
    box+=(--setenv KOVA_LINUX_NOTICES "/src/$notices")
fi
"${box[@]}" -- "${build[@]}" >&2

scan_paths=()
for artifact in "${artifacts[@]}"; do
    scan_paths+=("$src/$artifact")
done
python3 scripts/public-scan.py --build-root "$work" --build-root "$tools" \
    "${scan[@]}" "${scan_paths[@]}"
for artifact in "${artifacts[@]}"; do
    mv -T "$src/$artifact" "$out/${artifact##*/}"
    echo "$out/${artifact##*/}"
done
