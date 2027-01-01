# Discoveries — PR #163 speech-segment review fixes

- **Pending VAD onset must stay buffered**: `StreamingVadDetector` exposes
  `pending_speech_start_seconds`, covering hysteresis frames and partial frame samples, so
  `SpeechSegmenter::trim_buffer` retains audio until either speech opens or the candidate
  is rejected. Without this, a decoder push boundary inside the first seven speech frames
  dropped onset audio and emitted a later buffer slice with the original start offset.
- **Large pushes must split in `add_piece`**: a single VAD-closed segment can contain more
  than the configured maximum segment length; splitting inside `add_piece` (and merging
  only up to the remaining capacity) guarantees chunks never exceed `max_chunk_samples` or
  `window_ms`.
- **Production wrappers must forward stage-aware methods**: `LoadTrackingTranscriber` and
  `DynamicTranscriber` now forward `transcribe_tracked`, `transcribe_with_boundaries`,
  `transcribe_output`, `models`, `model_identity`, language/streaming capabilities, and
  `open_stream`. Worker retry tests run through `LoadTrackingTranscriber`, and
  `DynamicTranscriber` tests verify saved `asr_segment` stages resume without new model
  calls. `DynamicTranscriber` caches metadata from the last resolved snapshot for sync
  callers and falls back to the current ready snapshot.
- **Legacy SDK transcripts stay parseable**: new utterance language fields and transcript
  `languages` are optional in OpenAPI/Zod and in both hand-written SDK types, so older
  stored transcripts without them still parse; generated Zod schemas are optional for
  these fields while new servers still emit them.
- **Language normalization for filler post-processing**: utterance language tags are
  trimmed and normalized (for example `en-US` -> `en`) before filler lookup; empty/blank or
  unusable tags fall back to the transcript language.
