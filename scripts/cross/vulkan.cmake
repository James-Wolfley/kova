# llama-cpp-sys forwards CMAKE_* variables to CMake. Pin the target
# artifacts and host compiler separately, even under a Windows sysroot.
set(Vulkan_INCLUDE_DIR "$ENV{VULKAN_SDK}/Include" CACHE PATH "" FORCE)
set(Vulkan_LIBRARY "$ENV{VULKAN_SDK}/Lib/vulkan-1.lib" CACHE FILEPATH "" FORCE)
find_program(Vulkan_GLSLC_EXECUTABLE glslc NO_CMAKE_FIND_ROOT_PATH REQUIRED)
find_package(SPIRV-Headers CONFIG REQUIRED NO_CMAKE_FIND_ROOT_PATH)
set(GGML_VULKAN_SHADERS_GEN_TOOLCHAIN "${CMAKE_CURRENT_LIST_DIR}/vulkan-host.cmake")
include("${CMAKE_CURRENT_LIST_DIR}/../../crates/kova-voice/native/snac.cmake")
