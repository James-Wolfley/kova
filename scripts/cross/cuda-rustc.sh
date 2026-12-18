#!/usr/bin/env bash
# llama-cpp-sys-2 0.1.161 checks cfg!(target_os) on the Linux build
# script host when selecting CUDA libraries. Replace only those directives
# on this crate's Windows target invocation. Leave Cargo.lock untouched.
set -euo pipefail
if [[ ${CARGO_PKG_NAME:-} != llama-cpp-sys-2 || " $* " != *" --target x86_64-pc-windows-msvc "* ]]; then
    exec "$@"
fi
args=()
while (($#)); do
    if [[ $1 = -l ]]; then
        case "$2" in
            static=cudart_static|static=cublas_static|static=cublasLt_static)
                name="${2#static=}"
                args+=(-L "native=$CROSS_CUDA_BIN" -l "dylib=${name%_static}")
                shift 2
                continue ;;
            static=culibos) shift 2; continue ;;
        esac
    fi
    args+=("$1")
    shift
done
exec "${args[@]}"
