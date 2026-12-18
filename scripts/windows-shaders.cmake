# ExternalProject defaults to a deeply nested shader-generator build on Windows.
file(TO_CMAKE_PATH "$ENV{CARGO_TARGET_DIR}" target_dir)
set_property(DIRECTORY PROPERTY EP_BASE "${target_dir}/ep")

if(PROJECT_NAME STREQUAL "ggml")
    include("${CMAKE_CURRENT_LIST_DIR}/../crates/kova-voice/native/snac.cmake")
endif()
