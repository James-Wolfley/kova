# llama-cpp-sys forwards CMAKE_PROJECT_ggml_INCLUDE. Keep its normal
# C/C++ toolchain and Vulkan fallback. The bundled ggml-cuda build assumes
# nvcc flags and a single native toolkit. Compile its translation units with
# Linux clang++ and insert the resulting COFF objects in ggml.lib instead.
set(GGML_CUDA OFF CACHE BOOL "Kova builds CUDA objects separately" FORCE)
include("${CMAKE_CURRENT_LIST_DIR}/vulkan.cmake")

function(kova_add_cuda)
    if(DEFINED ENV{KOVA_CUDA_FLAGS_FILE})
        set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "$ENV{KOVA_CUDA_FLAGS_FILE}")
        file(READ "$ENV{KOVA_CUDA_FLAGS_FILE}" flags)
        string(STRIP "${flags}" GGML_KOVA_CUDA_FLAGS)
    endif()
    if(NOT GGML_KOVA_CUDA_FLAGS)
        message(FATAL_ERROR "Missing CUDA targets: source scripts/cross/cuda.sh")
    endif()
    set(src "${CMAKE_CURRENT_SOURCE_DIR}/src/ggml-cuda")
    file(GLOB sources "${src}/*.cu"
        "${src}/template-instances/fattn-tile*.cu"
        "${src}/template-instances/fattn-mma*.cu"
        "${src}/template-instances/mmq*.cu"
        "${src}/template-instances/mmf*.cu")
    ggml_cuda_fattn_vec_instances("${src}" vec)
    list(APPEND sources ${vec} "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/../../crates/kova-voice/native/cuda-routing.cu")
    kova_cuda_routing()
    get_directory_property(defs COMPILE_DEFINITIONS)
    list(FILTER defs INCLUDE REGEX "^GGML_CUDA_FA_")
    list(TRANSFORM defs PREPEND "-D")
    if(GGML_CUDA_GRAPHS)
        list(APPEND defs -DGGML_CUDA_USE_GRAPHS)
    endif()
    set(includes "-I${CMAKE_CURRENT_SOURCE_DIR}/src" "-I${CMAKE_CURRENT_SOURCE_DIR}/include"
        "-I$ENV{KOVA_CUDA_ROOT}/include/cccl")
    # Clang reads MSVC's INCLUDE automatically. Explicit -isystem paths
    # would hide cuda_wrappers/new, breaking device placement new in CUB.
    find_program(cuda_clang clang++ NO_CMAKE_FIND_ROOT_PATH REQUIRED)
    foreach(source IN LISTS sources)
        get_filename_component(name "${source}" NAME)
        if(name STREQUAL "unary.cu")
            set(source "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/cuda-unary.cu")
        endif()
        set(obj "${CMAKE_CURRENT_BINARY_DIR}/${name}.obj")
        add_custom_command(OUTPUT "${obj}"
            COMMAND "${cuda_clang}" --target=x86_64-pc-windows-msvc
                "--cuda-path=$ENV{KOVA_CUDA_ROOT}" ${GGML_KOVA_CUDA_FLAGS}
                -std=c++17 -O3 -DNDEBUG -fms-runtime-lib=dll -fexceptions
                -include "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/cuda-intrinsics.cuh"
                -DGGML_USE_CUDA -DNOMINMAX ${defs} ${includes}
                -MD -MF "${obj}.d" -c "${source}" -o "${obj}"
            DEPFILE "${obj}.d" DEPENDS "${source}" VERBATIM)
        list(APPEND objects "${obj}")
    endforeach()
    add_custom_target(kova_cuda_objects DEPENDS ${objects})
    add_dependencies(ggml kova_cuda_objects)
    set_source_files_properties(${objects} TARGET_DIRECTORY ggml PROPERTIES
        EXTERNAL_OBJECT TRUE GENERATED TRUE)
    target_sources(ggml PRIVATE ${objects})
    target_compile_definitions(ggml PUBLIC GGML_USE_CUDA)
endfunction()
cmake_language(DEFER CALL kova_add_cuda)
