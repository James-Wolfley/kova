#!/usr/bin/env bash
# Source after base.sh for Kova, or run `bash scripts/cross/cuda.sh probe`
# for a standalone compiler/linker check without Wine, xwin or a GPU.
cuda_scripts="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
export KOVA_CUDA_ROOT="${KOVA_CUDA_ROOT:-/opt/cuda}"

# Match CMake's numeric targets: bare numbers include PTX, -real only
# ships a cubin. Use the same Clang arguments in ggml and the standalone probe.
cuda_architectures="${CMAKE_CUDA_ARCHITECTURES:-75-real;80}"
if [[ ! $cuda_architectures =~ ^[0-9]{2,3}(-real)?(\;[0-9]{2,3}(-real)?)*$ ]]; then
    echo "Expected CMAKE_CUDA_ARCHITECTURES like '75-real;80' or '86-real'" >&2
    exit 2
fi
IFS=';' read -ra cuda_targets <<<"$cuda_architectures"
cuda_flags=()
for arch in "${cuda_targets[@]}"; do
    cuda_flags+=("--cuda-gpu-arch=sm_${arch%-real}")
    if [[ $arch != *-real ]]; then
        cuda_flags+=("--cuda-include-ptx=sm_$arch")
    fi
done

cuda_unpack() (
    local url="https://developer.download.nvidia.com/compute/cuda/redist/$1"
    local filename="${url##*/}" digest=$2
    shift 2
    cross_fetch "$url" "$digest"
    unzip -joq "$CROSS_TOOLS/$filename" "$@" -d "$CROSS_CUDA_BIN"
)

cuda_prepare() (
    mkdir -p "$CROSS_CUDA_BIN"
    exec 8>"$CROSS_CUDA_BIN/.lock"
    flock 8
    # NVIDIA redistrib_13.5.0.json, Windows x86_64. Only unpack the import
    # libraries and DLLs. The compiler, headers and libdevice run on Linux.
    cuda_unpack cuda_cudart/windows-x86_64/cuda_cudart-windows-x86_64-13.5.37-archive.zip \
        ef9747b13bd2c2c199a5f2756b56c94d0b5acf04556ce95ef4649122ee9b752a \
        '*/cuda.lib' '*/cudart.lib' '*/cudart64_13.dll'
    if [[ $1 = full ]]; then
        cuda_unpack libcublas/windows-x86_64/libcublas-windows-x86_64-13.10.0.20-archive.zip \
            468d90ff5680fd08fd9130e6e443c6e0c934f2f98b6ae4189960b9d9039e8969 \
            '*/cublas.lib' '*/cublasLt.lib' '*/cublas64_13.dll' '*/cublasLt64_13.dll'
    fi
)

cuda_probe() (
    cd "$CROSS_CUDA_BIN"
    # CUDA 13.5's hybrid loader in cudart.lib requires the MSVC SDK. Use
    # direct imports for this small check. Kova links NVIDIA's library.
    llvm-readobj --coff-exports cudart64_13.dll |
        awk 'BEGIN{print "LIBRARY cudart64_13.dll\nEXPORTS"} /Name: /{print $2}' >probe.def
    printf 'LIBRARY msvcrt.dll\nEXPORTS\natexit\n_initterm\nexit\n' >crt.def
    llvm-dlltool -m i386:x86-64 -d probe.def -l probe.lib
    llvm-dlltool -m i386:x86-64 -d crt.def -l crt.lib
    clang++ --target="$CROSS_TARGET" --cuda-path="$KOVA_CUDA_ROOT" \
        "${cuda_flags[@]}" -nocudainc -O2 -c "$cuda_scripts/cuda-probe.cu" -o probe.obj
    lld-link /entry:start /subsystem:console /nodefaultlib probe.obj probe.lib crt.lib /out:probe.exe
    llvm-readobj --coff-imports probe.exe >imports.txt
    for token in COFF-x86-64 cudart64_13.dll __cudaRegisterFatBinary __cudaRegisterFunction cudaLaunchKernel; do
        grep -F "$token" imports.txt
    done
    # PE truncates section names to eight bytes. Linux cuobjdump reads the
    # extracted fatbin directly, but cannot locate it inside a PE image.
    objcopy -O binary -j .nv_fatb probe.exe probe.fatbin
    "$KOVA_CUDA_ROOT/bin/cuobjdump" -lelf probe.fatbin >probe.cubins
    "$KOVA_CUDA_ROOT/bin/cuobjdump" -sass probe.fatbin >probe.sass
    "$KOVA_CUDA_ROOT/bin/cuobjdump" -ptx probe.fatbin >probe.ptx
    for arch in "${cuda_targets[@]}"; do
        grep -F ".sm_${arch%-real}.cubin" probe.cubins
        if [[ $arch != *-real ]]; then
            grep -Fx ".target sm_$arch" probe.ptx
            grep -F '.entry increment(' probe.ptx
        fi
    done
    grep -F 'Function : increment' probe.sass
    echo "Verified $PWD/probe.exe (static inspection only)"
)

if [[ ${BASH_SOURCE[0]} = "$0" ]]; then
    set -euo pipefail
    [[ ${1:-} = probe ]] || { echo "Usage: bash $0 probe" >&2; exit 2; }
    source "$cuda_scripts/base.sh"
    export CROSS_CUDA_BIN="$CROSS_TOOLS/cuda-probe"
    cuda_prepare probe
    cuda_probe
else
    # orpheus-cuda also builds the Vulkan fallback in Kova.
    source "$cuda_scripts/vulkan.sh"
    CROSS_FEATURES=kova-voice/orpheus-cuda
    export CROSS_CUDA_BIN="$CROSS_TOOLS/cuda-13.5"
    cuda_prepare full
    export LIB="$CROSS_CUDA_BIN;$LIB"
    # llama-cpp-sys tracks GGML_* changes for Cargo and forwards them to CMake.
    GGML_KOVA_CUDA_FLAGS="$(IFS=';'; echo "${cuda_flags[*]}")"
    export GGML_KOVA_CUDA_FLAGS
    # The pinned cmake-rs caller skips configure on an existing cache.
    # Let Ninja detect a changed target list even on incremental builds.
    export KOVA_CUDA_FLAGS_FILE="$CARGO_TARGET_DIR/kova-cuda-flags.txt"
    mkdir -p "$CARGO_TARGET_DIR"
    if [[ ! -f $KOVA_CUDA_FLAGS_FILE || $(<"$KOVA_CUDA_FLAGS_FILE") != "$GGML_KOVA_CUDA_FLAGS" ]]; then
        printf '%s\n' "$GGML_KOVA_CUDA_FLAGS" > "$KOVA_CUDA_FLAGS_FILE.$$"
        mv "$KOVA_CUDA_FLAGS_FILE.$$" "$KOVA_CUDA_FLAGS_FILE"
    fi
    export CMAKE_PROJECT_ggml_INCLUDE="$cuda_scripts/cuda.cmake"
    export RUSTC_WRAPPER="$cuda_scripts/cuda-rustc.sh"
fi
