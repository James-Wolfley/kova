#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/fetch-models.sh [--with-openwakeword] [--with-orpheus] [--sherpa-stt]

Downloads Sherpa KWS, Silero VAD, WeSpeaker, Parakeet and SNAC.
  --with-openwakeword  Add Hey Jarvis and its inputs (CC BY-NC-SA 4.0,
                       noncommercial use only).
  --with-orpheus       Add Unsloth's Orpheus GGUF (Llama 3.2 base).
  --sherpa-stt         Use the legacy ONNX model instead of Parakeet Unified English.
  -h, --help           Show this help without downloading models.

Review docs/model-licenses.md before downloading or using these models.
EOF
}

openwakeword=false
orpheus=false
sherpa=false
for arg in "$@"; do
    case "$arg" in
        --with-openwakeword) openwakeword=true ;;
        --with-orpheus) orpheus=true ;;
        --sherpa-stt) sherpa=true ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown option: $arg" >&2; usage >&2; exit 2 ;;
    esac
done

DEST="${KOVA_MODELS_DIR:-$HOME/.local/share/kova/models}"
mkdir -p "$DEST"

fetch_file() {
    local name="$1"
    local url="$2"
    local target="$DEST/$name"
    if [[ -f "$target" ]]; then
        echo "[ok] $name already installed"
        return 0
    fi
    echo "[dl] $name ..."
    local tmp
    tmp="$(mktemp "$DEST/.$name.XXXXXX.part")"
    trap 'rm -f "$tmp"' RETURN
    local headers=()
    if [[ "$url" == https://api.github.com/* ]]; then
        headers=(--header "Accept: application/octet-stream")
    fi
    curl --fail --location --retry 4 "${headers[@]}" --progress-bar --output "$tmp" -- "$url"
    if [[ -n ${3:-} ]]; then
        echo "$3  $tmp" | sha256sum --check -
    fi
    mv -f "$tmp" "$target"
    trap - RETURN
    echo "[ok] installed $name"
}

fetch_parakeet() {
    local target="$DEST/parakeet"
    if [[ -f "$target/encoder.int8.onnx" && -f "$target/decoder.int8.onnx" && -f "$target/joiner.int8.onnx" && -f "$target/tokens.txt" ]]; then
        echo "[ok] parakeet already installed"
        return 0
    fi
    echo "[dl] parakeet STT archive ..."
    local tmp stage
    tmp="$(mktemp "$DEST/.parakeet.XXXXXX.tar.bz2")"
    stage="$(mktemp -d "$DEST/.parakeet.XXXXXX")"
    trap 'rm -rf "$tmp" "$stage"' RETURN
    curl --fail --location --retry 4 \
        --progress-bar --output "$tmp" \
        "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2"
    tar --extract --bzip2 --file "$tmp" --directory "$stage" --strip-components=1
    rm -rf "$target"
    mv "$stage" "$target"
    rm -f "$tmp"
    trap - RETURN
    echo "[ok] installed parakeet"
}

fetch_kws() {
    local target="$DEST/kws"
    if [[ -f "$target/tokens.txt" ]] && compgen -G "$target/encoder*.onnx" >/dev/null; then
        echo "[ok] kws already installed"
        return 0
    fi
    echo "[dl] sherpa-onnx KWS (custom wake word) archive ..."
    local tmp stage
    tmp="$(mktemp "$DEST/.kws.XXXXXX.tar.bz2")"
    stage="$(mktemp -d "$DEST/.kws.XXXXXX")"
    trap 'rm -rf "$tmp" "$stage"' RETURN
    curl --fail --location --retry 4 \
        --progress-bar --output "$tmp" \
        "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2"
    tar --extract --bzip2 --file "$tmp" --directory "$stage" --strip-components=1
    rm -rf "$target"
    mv "$stage" "$target"
    rm -f "$tmp"
    trap - RETURN
    echo "[ok] installed kws"
}

fetch_kws
if [[ "$openwakeword" == true ]]; then
    WAKE_API="https://api.github.com/repos/dscripka/openWakeWord/releases/assets"
    fetch_file "melspectrogram.onnx" "$WAKE_API/129656233"
    fetch_file "embedding_model.onnx" "$WAKE_API/129656245"
    fetch_file "hey_jarvis_v0.1.onnx" "$WAKE_API/129656242"
fi
fetch_file "silero_vad.onnx" "https://raw.githubusercontent.com/snakers4/silero-vad/57053ec6ef95ab4704d380e3ff5b98c2f093586c/src/silero_vad/data/silero_vad.onnx"
fetch_file "wespeaker_en_voxceleb_resnet34_LM.onnx" "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/wespeaker_en_voxceleb_resnet34_LM.onnx"
if $sherpa; then
    fetch_parakeet
else
    fetch_file parakeet-unified-en-0.6b-Q8_0.gguf \
        https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/7e948f21b7bdbac698d3318db9d350f1096f3b6c/parakeet-unified-en-0.6b-Q8_0.gguf \
        4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795
fi
fetch_file "snac.onnx" "https://huggingface.co/onnx-community/snac_24khz-ONNX/resolve/f317cdff7efb7b2a63148c9e68bbb0320fe629a1/onnx/decoder_model.onnx"
if [[ "$orpheus" == true ]]; then
    fetch_file "orpheus-3b-q4_k_m.gguf" "https://huggingface.co/unsloth/orpheus-3b-0.1-ft-GGUF/resolve/e2b00302c46af8205f521f60016600aa25a068e6/orpheus-3b-0.1-ft-Q4_K_M.gguf"
fi

echo "Selected Kova models ready in $DEST"
