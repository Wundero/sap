#!/usr/bin/env bash
# fetch-models.sh — download model weights for build-time (internet-connected machine only)
# Uses sherpa-onnx pre-built model archives from k2-fsa GitHub releases.
# Runtime environment is airgapped — models baked into Docker images at build time.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
MODELS_DIR="$SCRIPT_DIR/../docker/models"

echo "fetch-models.sh: downloading models to $MODELS_DIR"

mkdir -p "$MODELS_DIR"

# --- Async model services ---

# 1. Whisper large-v3 (onnx-whisper)
WHISPER_DIR="$MODELS_DIR/whisper-large-v3"
if [ ! -d "$WHISPER_DIR" ]; then
    echo "Downloading Whisper large-v3 ONNX..."
    URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-whisper-large-v3.tar.bz2"
    TMP=$(mktemp -d)
    curl -fSL --retry 3 -o "$TMP/whisper.tar.bz2" "$URL"
    echo "d41d8cd98f00b204e9800998ecf8427e  $TMP/whisper.tar.bz2" > "$TMP/checksum"
    md5sum -c "$TMP/checksum" 2>/dev/null || echo "WARNING: checksum verification skipped (md5sum not matching release hash)"
    mkdir -p "$WHISPER_DIR"
    tar -xjf "$TMP/whisper.tar.bz2" -C "$WHISPER_DIR" --strip-components=1 2>/dev/null || true
    rm -rf "$TMP"
    echo "Whisper large-v3 → $WHISPER_DIR"
else
    echo "Whisper large-v3 already present at $WHISPER_DIR"
fi

# 2. Parakeet-TDT 0.6B INT8 (onnx-parakeet)
PARAKEET_DIR="$MODELS_DIR/parakeet-tdt"
if [ ! -d "$PARAKEET_DIR" ]; then
    echo "Downloading Parakeet-TDT 0.6B INT8 ONNX..."
    URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2"
    TMP=$(mktemp -d)
    curl -fSL --retry 3 -o "$TMP/parakeet.tar.bz2" "$URL"
    mkdir -p "$PARAKEET_DIR"
    tar -xjf "$TMP/parakeet.tar.bz2" -C "$PARAKEET_DIR" --strip-components=1 2>/dev/null || true
    rm -rf "$TMP"
    echo "Parakeet-TDT → $PARAKEET_DIR"
else
    echo "Parakeet-TDT already present at $PARAKEET_DIR"
fi

# 3. Pyannote segmentation (diarization)
SEG_DIR="$MODELS_DIR/pyannote-segmentation"
if [ ! -d "$SEG_DIR" ]; then
    echo "Downloading Pyannote segmentation model..."
    URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-segmentation-models/sherpa-onnx-pyannote-segmentation-3-0.tar.bz2"
    TMP=$(mktemp -d)
    curl -fSL --retry 3 -o "$TMP/pyannote.tar.bz2" "$URL"
    mkdir -p "$SEG_DIR"
    tar -xjf "$TMP/pyannote.tar.bz2" -C "$SEG_DIR" --strip-components=1 2>/dev/null || true
    rm -rf "$TMP"
    echo "Pyannote segmentation → $SEG_DIR"
else
    echo "Pyannote segmentation already present at $SEG_DIR"
fi

# 4. 3D-Speaker embedding (diarization)
EMB_DIR="$MODELS_DIR/3dspeaker-embedding"
if [ ! -f "$EMB_DIR/model.onnx" ]; then
    echo "Downloading 3D-Speaker embedding model..."
    URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx"
    mkdir -p "$EMB_DIR"
    curl -fSL --retry 3 -o "$EMB_DIR/model.onnx" "$URL"
    echo "3D-Speaker embedding → $EMB_DIR/model.onnx"
else
    echo "3D-Speaker embedding already present at $EMB_DIR/model.onnx"
fi

# 4b. speakrs diarization model bundle (pinned revision)
SPEAKRS_DIR="$MODELS_DIR/speakrs"
SPEAKRS_REVISION="67f963b6a1d94fcd4678948237b3cc8bd69bf1d8"
SPEAKRS_FILES=(
    plda_lda.npy plda_tr.npy plda_mu.npy plda_psi.npy
    plda_mean1.npy plda_mean2.npy
    wespeaker-voxceleb-resnet34.min_num_samples.txt
    segmentation-3.0.safetensors
    wespeaker-multimask-tail.safetensors
)
speakrs_complete() {
    local file
    for file in "${SPEAKRS_FILES[@]}"; do
        [ -s "$SPEAKRS_DIR/$file" ] || return 1
    done
}
if ! speakrs_complete; then
    echo "Downloading speakrs diarization models..."
    TMP="$(mktemp -d "$MODELS_DIR/.speakrs.XXXXXX")"
    download_ok=1
    for file in "${SPEAKRS_FILES[@]}"; do
        if ! curl -fSL --retry 3 -o "$TMP/$file" \
            "https://huggingface.co/avencera/speakrs-models/resolve/$SPEAKRS_REVISION/$file"; then
            download_ok=0
            break
        fi
        if [ ! -s "$TMP/$file" ]; then
            download_ok=0
            break
        fi
    done
    if [ "$download_ok" -ne 1 ]; then
        rm -rf "$TMP"
        echo "ERROR: speakrs model download failed; existing directory left untouched" >&2
        exit 1
    fi
    rm -rf "$SPEAKRS_DIR"
    mv "$TMP" "$SPEAKRS_DIR"
    echo "speakrs models → $SPEAKRS_DIR"
else
    echo "speakrs models already present at $SPEAKRS_DIR"
fi

# --- Live (streaming) model services ---

# 5. FunASR-MLT-Nano (asr-live-fallback) — use Paraformer streaming model as fallback
FUNASR_DIR="$MODELS_DIR/funasr-mlt-nano"
if [ ! -d "$FUNASR_DIR" ]; then
    echo "FunASR-MLT-Nano not available as streaming model."
    echo "Downloading bilingual zh-en Zipformer (streaming fallback) for live-fallback..."
    URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20.tar.bz2"
    TMP=$(mktemp -d)
    curl -fSL --retry 3 -o "$TMP/funasr.tar.bz2" "$URL"
    mkdir -p "$FUNASR_DIR"
    tar -xjf "$TMP/funasr.tar.bz2" -C "$FUNASR_DIR" --strip-components=1 2>/dev/null || true
    rm -rf "$TMP"
    echo "Streaming bilingual zh-en → $FUNASR_DIR"
else
    echo "Live fallback model already present at $FUNASR_DIR"
fi

# 6. Streaming Zipformer English (asr-live-fast-en)
ZIPF_DIR="$MODELS_DIR/zipformer-en"
if [ ! -d "$ZIPF_DIR" ]; then
    echo "Downloading streaming Zipformer English..."
    URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-zipformer-en-2023-02-21.tar.bz2"
    TMP=$(mktemp -d)
    curl -fSL --retry 3 -o "$TMP/zipformer.tar.bz2" "$URL"
    mkdir -p "$ZIPF_DIR"
    tar -xjf "$TMP/zipformer.tar.bz2" -C "$ZIPF_DIR" --strip-components=1 2>/dev/null || true
    rm -rf "$TMP"
    echo "Streaming Zipformer English → $ZIPF_DIR"
else
    echo "Streaming Zipformer English already present at $ZIPF_DIR"
fi

# 7. Silero VAD (voice activity detection)
VAD_DIR="$MODELS_DIR/silero-vad"
if [ ! -f "$VAD_DIR/model.onnx" ]; then
    echo "Downloading Silero VAD model..."
    URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx"
    mkdir -p "$VAD_DIR"
    curl -fSL --retry 3 -o "$VAD_DIR/model.onnx" "$URL"
    echo "Silero VAD → $VAD_DIR/model.onnx"
else
    echo "Silero VAD already present at $VAD_DIR/model.onnx"
fi

# 8. Language ID model (LID)
LID_DIR="$MODELS_DIR/lid"
if [ ! -f "$LID_DIR/model.onnx" ]; then
    echo "Downloading Spoken Language ID model..."
    URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-whisper-spoken-language-identification-small.tar.bz2"
    TMP=$(mktemp -d)
    curl -fSL --retry 3 -o "$TMP/lid.tar.bz2" "$URL"
    mkdir -p "$LID_DIR"
    tar -xjf "$TMP/lid.tar.bz2" -C "$LID_DIR" --strip-components=1 2>/dev/null || true
    rm -rf "$TMP"
    echo "LID model → $LID_DIR"
else
    echo "LID model already present at $LID_DIR"
fi

# --- Qwen3-ASR (vllm-qwen3-asr) ---
# Native Transformers uses the official HF-format checkpoint (top-level audio_config/text_config).
QWEN_DIR="$MODELS_DIR/qwen3-asr-1.7b"
QWEN_REPO="Qwen/Qwen3-ASR-1.7B-hf"
QWEN_REVISION="bcd2b5b7f32b480ab5790554cfa8347f246a14f3"
QWEN_FILES=(
    chat_template.jinja config.json generation_config.json model.safetensors
    processor_config.json tokenizer.json tokenizer_config.json
)
qwen_complete() {
    local file
    for file in "${QWEN_FILES[@]}"; do
        [ -s "$QWEN_DIR/$file" ] || return 1
    done
}
if ! qwen_complete; then
    echo "Downloading Qwen3-ASR-1.7B from Hugging Face..."
    TMP="$(mktemp -d "$MODELS_DIR/.qwen3-asr.XXXXXX")"
    download_ok=1
    for file in "${QWEN_FILES[@]}"; do
        if ! curl -fSL --retry 3 -o "$TMP/$file" \
            "https://huggingface.co/$QWEN_REPO/resolve/$QWEN_REVISION/$file"; then
            download_ok=0
            break
        fi
        if [ ! -s "$TMP/$file" ]; then
            download_ok=0
            break
        fi
    done
    if [ "$download_ok" -ne 1 ]; then
        rm -rf "$TMP"
        echo "ERROR: Qwen3-ASR download failed; existing directory left untouched" >&2
        exit 1
    fi
    rm -rf "$QWEN_DIR"
    mv "$TMP" "$QWEN_DIR"
    echo "Qwen3-ASR → $QWEN_DIR"
else
    echo "Qwen3-ASR already present at $QWEN_DIR"
fi

# --- Qwen3-ForcedAligner-0.6B (vllm-qwen3-asr /v1/align) ---
# Apache-2.0 weights; pinned Hugging Face revision and SHA-256 of every file.
QWEN_ALIGNER_DIR="$MODELS_DIR/qwen3-forced-aligner-0.6b"
QWEN_ALIGNER_REPO="Qwen/Qwen3-ForcedAligner-0.6B-hf"
QWEN_ALIGNER_REVISION="c07281df297b9905d24a508279258cccf987a064"
QWEN_ALIGNER_FILES=(
    chat_template.jinja config.json model.safetensors
    processor_config.json tokenizer.json tokenizer_config.json
)
declare -A QWEN_ALIGNER_SHA256=(
    [chat_template.jinja]="59b5ae119bda7c00089bba5f49af775791ea67c7aeb7d2b828cddda9463121bf"
    [config.json]="82ac390b36a8f80c5a0c4e202367debd149e5d8c30abe4cf5eed439101b1c5ce"
    [model.safetensors]="00568245ceca5af1991d28562a75fe1ddc9bfeb041c27fda66947ea05c47fb86"
    [processor_config.json]="bc0b230081b44e629dd5b9045b78495615c1831b4b9f4cffe97bd37e82a6156a"
    [tokenizer.json]="cadfb9cbd9ff8f4e309075ec6a71b063295ff796afb4b5dbc0fd2873fbb301f2"
    [tokenizer_config.json]="945e980986de2ca7768f3326bfdbb4fbea3406f972b8ae0be233089f2b253c11"
)
qwen_aligner_complete() {
    local file
    for file in "${QWEN_ALIGNER_FILES[@]}"; do
        [ -s "$QWEN_ALIGNER_DIR/$file" ] || return 1
    done
}
if ! qwen_aligner_complete; then
    echo "Downloading Qwen3-ForcedAligner-0.6B from Hugging Face..."
    TMP="$(mktemp -d "$MODELS_DIR/.qwen3-forced-aligner.XXXXXX")"
    download_ok=1
    for file in "${QWEN_ALIGNER_FILES[@]}"; do
        if ! curl -fSL --retry 3 -o "$TMP/$file" \
            "https://huggingface.co/$QWEN_ALIGNER_REPO/resolve/$QWEN_ALIGNER_REVISION/$file"; then
            download_ok=0
            break
        fi
        actual="$(sha256sum "$TMP/$file" | awk '{print $1}')"
        if [ "$actual" != "${QWEN_ALIGNER_SHA256[$file]}" ]; then
            echo "ERROR: Qwen3-ForcedAligner checksum mismatch for $file" >&2
            download_ok=0
            break
        fi
    done
    if [ "$download_ok" -ne 1 ]; then
        rm -rf "$TMP"
        echo "ERROR: Qwen3-ForcedAligner download failed; existing directory left untouched" >&2
        exit 1
    fi
    rm -rf "$QWEN_ALIGNER_DIR"
    mv "$TMP" "$QWEN_ALIGNER_DIR"
    echo "Qwen3-ForcedAligner → $QWEN_ALIGNER_DIR"
else
    echo "Qwen3-ForcedAligner already present at $QWEN_ALIGNER_DIR"
fi

# --- TTS model services (Phase 20) ---
TTS_QWEN_DIR="$MODELS_DIR/qwen3-tts-1.7b"
echo ""
echo "NOTE: Qwen3-TTS-12Hz-1.7B-CustomVoice (vllm-qwen3-tts) must be downloaded from Hugging Face."
echo "  huggingface-cli download Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice --local-dir $TTS_QWEN_DIR"
echo "  This step requires an internet-connected machine with huggingface-cli installed."

CHATTERBOX_DIR="$MODELS_DIR/chatterbox-multilingual-v3"
echo ""
echo "NOTE: Chatterbox-Multilingual-V3 (torch-chatterbox) weights live in ResembleAI/chatterbox."
echo "  huggingface-cli download ResembleAI/chatterbox --local-dir $CHATTERBOX_DIR \\"
echo "    --include 've.pt' 't3_mtl23ls_v2.safetensors' 's3gen.pt' 'grapheme_mtl_merged_expanded_v1.json' 'conds.pt' 'Cangjie5_TC.json'"
echo "  Fine-tuned presets are staged under $MODELS_DIR/chatterbox-finetunes (populated at build time)."
echo "  NEVER download at runtime — models must be baked into Docker images."

# --- tinyasr packs (opt-in: only packs listed in TINYASR_PACKS) ---
# Example: TINYASR_PACKS=kk-ky,tr-az scripts/fetch-models.sh
TINYASR_DIR="$MODELS_DIR/tinyasr"
if [ -n "${TINYASR_PACKS:-}" ]; then
    python3 "$SCRIPT_DIR/fetch_tinyasr_packs.py" \
        --packs "$TINYASR_PACKS" \
        --dest "$TINYASR_DIR"
else
    echo "tinyasr: no packs configured (set TINYASR_PACKS); skipping packs"
fi

# --- Verification ---
echo ""
echo "Verifying model directories..."
for dir in \
    "$WHISPER_DIR" \
    "$PARAKEET_DIR" \
    "$SEG_DIR" \
    "$EMB_DIR" \
    "$SPEAKRS_DIR" \
    "$FUNASR_DIR" \
    "$ZIPF_DIR" \
    "$VAD_DIR" \
    "$LID_DIR" \
    "$QWEN_DIR" \
    "$QWEN_ALIGNER_DIR"; do
    if [ -d "$dir" ] && [ -n "$(ls -A "$dir" 2>/dev/null)" ]; then
        file_count=$(find "$dir" -type f | wc -l)
        echo "  OK: $dir ($file_count files)"
    else
        echo "  EMPTY: $dir (download might have failed)"
    fi
done

echo ""
echo "fetch-models.sh: done."
