#!/usr/bin/env bash
# Sourced before building llama-cpp-sys for x86_64-pc-windows-msvc.
# Keep Linux system headers off clang-cl's include path. Only the portable
# Vulkan and SPIR-V headers belong in the Windows build.
kova_prepare_vulkan() {
    local sdk="${CROSS_TOOLS:?}/vulkan" include="${VULKAN_INCLUDE_DIR:-/usr/include}"
    local tool dir lock
    for tool in cmake ninja llvm-dlltool llvm-rc llvm-mt glslc clang clang++; do
        command -v "$tool" >/dev/null || { echo "Vulkan build needs $tool" >&2; return 1; }
    done
    mkdir -p "$sdk/Include" "$sdk/Lib"
    exec {lock}>"$sdk/.setup.lock"
    flock "$lock"
    for dir in vulkan vk_video spirv; do
        if [[ ! -d "$include/$dir" ]]; then
            echo "Missing $include/$dir. Install Vulkan-Headers and SPIRV-Headers." >&2
            return 1
        fi
        ln -sfnT "$(realpath "$include/$dir")" "$sdk/Include/$dir"
    done

    # Khronos publishes the exact Windows loader exports. The target's
    # graphics driver supplies vulkan-1.dll at runtime.
    CROSS_TOOLS="$sdk" cross_fetch \
        https://raw.githubusercontent.com/KhronosGroup/Vulkan-Loader/v1.4.321/loader/vulkan-1.def \
        9ba339b7f5ee2df28487698a6840ecf095fac58b415c2c89ad9f161e9d316378
    llvm-dlltool -m i386:x86-64 -d "$sdk/vulkan-1.def" -l "$sdk/Lib/vulkan-1.tmp"
    mv "$sdk/Lib/vulkan-1.tmp" "$sdk/Lib/vulkan-1.lib"
    exec {lock}>&-
    export VULKAN_SDK="$sdk"
    export CMAKE_GENERATOR=Ninja
    # xwin supplies only the release CRT. CMake defaults to debug probes.
    export CMAKE_TRY_COMPILE_CONFIGURATION=Release
    export CXXFLAGS_x86_64_pc_windows_msvc="${CXXFLAGS_x86_64_pc_windows_msvc:-} /EHsc"
    export CMAKE_PROJECT_ggml_INCLUDE="$CROSS_ROOT/scripts/cross/vulkan.cmake"
    # libclang does not inherit clang-cl's MSVC include directories via cc-rs.
    local -a dirs
    IFS=';' read -ra dirs <<<"$INCLUDE"
    for dir in "${dirs[@]}"; do
        BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_msvc+=" -isystem \"$dir\""
    done
    export BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_msvc
    CROSS_FEATURES=kova-voice/orpheus
}
kova_prepare_vulkan
