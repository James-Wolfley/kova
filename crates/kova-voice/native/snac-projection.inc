// Kova's SNAC sampler only reads stop IDs and the active 4096-code slot.
// A single fixed suffix keeps graph pointers stable across all seven slots.
// Preserve original token indices and llama_get_logits()'s full row stride.
constexpr int first = 128000;
constexpr int audio = 128266;
constexpr int end = audio + 7 * 4096;
auto * head = model.output;
const auto & vocab = model.vocab;
// Avoid split or CPU-repacked buffers with backend-specific row layouts.
const char * device = head->buffer ? ggml_backend_buffer_name(head->buffer) : "";
const auto on_device = [device](const char * prefix) {
    const auto n = std::strlen(prefix);
    return !std::strncmp(device, prefix, n) && device[n] &&
           std::strspn(device + n, "0123456789") == std::strlen(device + n);
};
bool snac = !std::getenv("KOVA_SNAC_FULL_LOGITS") &&
            (on_device("CUDA") || on_device("Vulkan")) &&
            !model.output_s && loras->empty() && samplers.empty() &&
            head->ne[0] == 3072 && head->ne[1] == vocab.n_tokens() &&
            head->ne[1] >= end && ggml_is_contiguous(head) &&
            std::strcmp(vocab.token_get_text(audio), "<custom_token_10>") == 0 &&
            std::strcmp(vocab.token_get_text(end - 1), "<custom_token_28681>") == 0;
// A tokenizer with any additional stop below first needs the original head.
for (int id = 0; snac && id < first; ++id) {
    snac = !vocab.is_eog(id);
}
if (snac) {
    head = ggml_view_2d(ctx0, head, head->ne[0], head->ne[1] - first,
                        head->nb[1], first * head->nb[1]);
}
cur = build_lora_mm(head, cur, model.output_s);
// Only the default decode path knows how to expand a compact output row.
// Keep the existing full tensor for encoding, training and external callbacks.
const char * full_transfer = std::getenv("KOVA_SNAC_FULL_TRANSFER");
const bool compact = snac && params.gtype == LLM_GRAPH_TYPE_DEFAULT &&
                     !params.cparams.training && !params.cparams.cb_eval &&
                     !params.cparams.embeddings && !params.cparams.embeddings_nextn &&
                     n_outputs == 1 && cur->type == GGML_TYPE_F32 &&
                     cur->ne[0] == vocab.n_tokens() - first && ggml_nrows(cur) == 1 &&
                     ggml_is_contiguous(cur) && !(full_transfer && !std::strcmp(full_transfer, "1"));
if (snac && !compact) {
    cur = ggml_pad_ext(ctx0, cur, first, 0, 0, 0, 0, 0, 0, 0);
}
cb(cur, compact ? "kova_snac_suffix_128000" : "result_output", -1);
