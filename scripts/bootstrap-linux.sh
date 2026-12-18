#!/usr/bin/env bash
set -euo pipefail

die() { echo "bootstrap: $*" >&2; exit 1; }
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
[[ $(uname -sm) == 'Linux x86_64' ]] && getconf GNU_LIBC_VERSION >/dev/null ||
    die "requires x86_64 Linux with glibc"
for tool in curl sha256sum tar bzip2; do
    command -v "$tool" >/dev/null || die "missing $tool"
done

rust=1.100.1
host=x86_64-unknown-linux-gnu
sherpa=sherpa-onnx-v2.0.3-linux-x64-static-lib
archive=$sherpa.tar.bz2
sherpa_sha=f927e695d29b8c7ea3fda97eed215204b210fd57f9faf990a93377bac098ad57
rustup_sha=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13

verify() {
    printf '%s  %s\n' "$1" "$2" | sha256sum --check -
}

download() {
    curl -q --fail --location --proto '=https' --retry 3 --output "$2" "$1"
    verify "$3" "$2"
}

check_setup() {
    local dir=$1 lib=$1/sherpa-onnx/$sherpa/lib
    verify "$sherpa_sha" "$dir/sherpa-onnx/$archive"
    [[ -s $lib/libsherpa-onnx-c-api.a && -s $lib/libonnxruntime.a ]] ||
        die "missing static libraries in $lib"
    export CARGO_HOME="$PWD/$dir/cargo" RUSTUP_HOME="$PWD/$dir/rustup"
    "$CARGO_HOME/bin/cargo" --version
    [[ $("$CARGO_HOME/bin/rustc" --version) == "rustc $rust "* ]] ||
        die "expected Rust $rust. See docs/build.md"
}

unset RUSTUP_TOOLCHAIN RUSTUP_DIST_SERVER RUSTUP_UPDATE_ROOT RUSTUP_DIST_ROOT
[[ ! -L .toolchain ]] || die "refusing a symlink at .toolchain"
if [[ -e .toolchain ]]; then
    echo "Checking existing .toolchain. For recovery see docs/build.md."
    check_setup .toolchain
    exit 0
fi

# Stage on the same filesystem so an interrupted download leaves no partial setup.
stage=$(mktemp -d .bootstrap.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
mkdir -p "$stage/install/sherpa-onnx"
download "https://static.rust-lang.org/rustup/archive/1.29.4/$host/rustup-init" \
    "$stage/rustup-init" "$rustup_sha"
chmod 700 "$stage/rustup-init"
export CARGO_HOME="$PWD/$stage/install/cargo" RUSTUP_HOME="$PWD/$stage/install/rustup"
"$stage/rustup-init" -y --no-modify-path --profile minimal \
    --default-host "$host" --default-toolchain "$rust"

dest=$stage/install/sherpa-onnx
download "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.3/$archive" \
    "$dest/$archive" "$sherpa_sha"
tar --no-same-owner -xjf "$dest/$archive" -C "$dest"
check_setup "$stage/install"
mv -Tn "$stage/install" .toolchain
[[ ! -e $stage/install ]] || die ".toolchain appeared during installation"
./scripts/cargo --version
