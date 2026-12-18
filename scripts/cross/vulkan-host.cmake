# ggml builds vulkan-shaders-gen as a separate native CMake project.
set(CMAKE_C_COMPILER clang)
set(CMAKE_CXX_COMPILER clang++)
set(CMAKE_C_FLAGS "")
set(CMAKE_CXX_FLAGS "")

# Each Ninja job otherwise launches up to 16 glslc processes. Limit each
# generator to one slot in a private copy, leaving Cargo's sources intact.
if(CMAKE_PROJECT_NAME STREQUAL "vulkan-shaders-gen")
    include_guard(GLOBAL)
    set(src "${CMAKE_SOURCE_DIR}/vulkan-shaders-gen.cpp")
    set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${src}")
    file(READ "${src}" code)
    string(REPLACE "std::min(16u, std::thread::hardware_concurrency())" "1u" bounded "${code}")
    if(code STREQUAL bounded)
        message(FATAL_ERROR "Review the shader concurrency limit for this llama.cpp version")
    endif()
    file(CONFIGURE OUTPUT "${CMAKE_BINARY_DIR}/bounded.cpp" CONTENT "@bounded@" @ONLY)
    cmake_language(DEFER CALL set_property TARGET vulkan-shaders-gen PROPERTY SOURCES "${CMAKE_BINARY_DIR}/bounded.cpp")
endif()
