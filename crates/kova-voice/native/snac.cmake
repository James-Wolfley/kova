# Included during project(ggml), before llama.cpp adds its src directory.
# Patch the graph and its consumer together, only in the build directory.
function(kova_snac_projection)
    get_target_property(src llama SOURCE_DIR)
    get_target_property(bin llama BINARY_DIR)
    set(original "${src}/models/llama.cpp")
    set(context_src "${src}/llama-context.cpp")
    set(fragment "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/snac-projection.inc")
    set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${original}" "${context_src}" "${fragment}")
    file(READ "${original}" graph)
    file(READ "${context_src}" context)
    file(READ "${fragment}" projection)
    # llama-cpp-sys-2 0.1.161. A changed graph or another logits consumer
    # needs review even if both replacement strings still happen to match.
    string(SHA256 graph_hash "${graph}")
    string(SHA256 context_hash "${context}")
    set(head [=[cur = build_lora_mm(model.output, cur, model.output_s);

        cb(cur, "result_output", -1);]=])
    set(copy "ggml_backend_tensor_get_async(backend_res, t_logits, logits_out, 0, n_outputs*n_vocab*sizeof(float));")
    string(FIND "${graph}" "${head}" pos)
    string(FIND "${context}" "${copy}" copy_pos)
    get_target_property(sources llama SOURCES)
    # The model glob is absolute, while llama-context.cpp is listed directly.
    set(context_entry "llama-context.cpp")
    if(context_src IN_LIST sources)
        set(context_entry "${context_src}")
    endif()
    if(NOT graph_hash STREQUAL "10af5226730900378be77318691f4acbfccb46809c41a81a195a0ca0d5d48109"
       OR NOT context_hash STREQUAL "904c41cb688900936db135159f37c1b9803bdb79ce04a25c326400078a82532f"
       OR pos EQUAL -1 OR copy_pos EQUAL -1
       OR NOT original IN_LIST sources OR NOT context_entry IN_LIST sources)
        message(FATAL_ERROR "Review Kova's SNAC projection and transfer for this llama.cpp version")
    endif()
    string(REPLACE "${head}" "${projection}" graph "${graph}")
    set(transfer [=[if (std::strcmp(ggml_get_name(t_logits), "kova_snac_suffix_128000") == 0) {
                    constexpr int64_t first = 128000;
                    GGML_ASSERT(n_outputs == 1 && n_vocab > first);
                    GGML_ASSERT(t_logits->type == GGML_TYPE_F32 && ggml_is_contiguous(t_logits));
                    GGML_ASSERT(t_logits->ne[0] == n_vocab - first && ggml_nrows(t_logits) == 1);
                    // An earlier decode without a logits read may still be writing a full row.
                    if (n_queued_tokens > n_tokens_all) {
                        ggml_backend_sched_synchronize(sched.get());
                    }
                    std::memset(logits_out, 0, first*sizeof(float));
                    ggml_backend_tensor_get_async(backend_res, t_logits, logits_out + first, 0, ggml_nbytes(t_logits));
                } else {
                    ggml_backend_tensor_get_async(backend_res, t_logits, logits_out, 0, n_outputs*n_vocab*sizeof(float));
                }]=])
    string(REPLACE "${copy}" "${transfer}" context "${context}")
    set(output "${bin}/kova-llama.cpp")
    set(context_output "${bin}/kova-llama-context.cpp")
    file(CONFIGURE OUTPUT "${output}" CONTENT "#include <cstdlib>\n#include <cstring>\n${graph}" @ONLY)
    file(CONFIGURE OUTPUT "${context_output}" CONTENT "${context}" @ONLY)
    list(REMOVE_ITEM sources "${original}" "${context_entry}")
    list(APPEND sources "${output}" "${context_output}")
    set_property(TARGET llama PROPERTY SOURCES "${sources}")
    target_include_directories(llama PRIVATE "${src}/models")
endfunction()

cmake_language(DEFER DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/.." CALL kova_snac_projection)

# CUDA must yield incompatible GPUs before llama.cpp drops duplicate PCI IDs.
# Keep ggml-cuda's private registry intact: buffer types index it by CUDA ordinal.
function(kova_cuda_routing)
    get_target_property(src ggml SOURCE_DIR)
    get_target_property(bin ggml BINARY_DIR)
    get_target_property(sources ggml SOURCES)
    set(entry "ggml-backend-reg.cpp")
    set(original "${src}/${entry}")
    if(original IN_LIST sources)
        set(entry "${original}")
    endif()
    set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${original}")
    file(READ "${original}" registry)
    string(SHA256 hash "${registry}")
    set(register "register_device(ggml_backend_reg_dev_get(reg, i));")
    string(FIND "${registry}" "${register}" pos)
    if(NOT hash STREQUAL "0f63c69ad083e0744872f57d59d049b069283303f5bbc646222907d779afe4d1"
       OR pos EQUAL -1 OR NOT entry IN_LIST sources)
        message(FATAL_ERROR "Review Kova CUDA routing and physical ordinals for this ggml version")
    endif()
    set(filter [=[if (reg == ggml_backend_cuda_reg() && !kova_cuda_usable(static_cast<int>(i))) {
                GGML_LOG_WARN("Kova: skipping CUDA%zu, leaving this GPU available to Vulkan\n", i);
                continue;
            }
            register_device(ggml_backend_reg_dev_get(reg, i));]=])
    string(REPLACE "${register}" "${filter}" registry "${registry}")
    set(output "${bin}/kova-backend-reg.cpp")
    file(CONFIGURE OUTPUT "${output}" CONTENT
        "extern \"C\" bool kova_cuda_usable(int);\n${registry}" @ONLY)
    list(REMOVE_ITEM sources "${entry}")
    list(APPEND sources "${output}")
    set_property(TARGET ggml PROPERTY SOURCES "${sources}")
    target_include_directories(ggml PRIVATE "${src}")
    if(TARGET ggml-cuda)
        target_sources(ggml-cuda PRIVATE "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/cuda-routing.cu")
    endif()
endfunction()

if(GGML_CUDA)
    cmake_language(DEFER CALL kova_cuda_routing)
endif()
