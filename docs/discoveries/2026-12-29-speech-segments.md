# Discoveries — speech segments and per-utterance language (#132)

- **Stage key change protects retries**: saved ASR stage rows moved from `asr_window` to
  `asr_segment`, and the chunked model identity now includes a segmentation version plus a
  SHA-256 hash of diarized speaker-boundary split points. This prevents old fixed-window
  results from being reused while allowing retries to resume from saved detection chunks.
- **Diarization now runs before transcription**: `ProcessingPipeline` diarizes first so
  speaker changes split speech detection chunks. Retry behavior changed accordingly: a
  diarization failure leaves no saved ASR chunks and the retry transcribes after diarization
  succeeds, while a failure after ASR (for example speaker matching) still reuses saved
  diarization and `asr_segment` results.
- **Streaming segmentation stays bounded**: `SpeechSegmenter` feeds earshot a streaming
  `StreamingVadDetector` and keeps only the active/current chunk audio (bounded by the
  detection maximum plus the input batch), dropping long silences and trimming consumed
  prefixes. A two-hour-plus synthetic stream test keeps buffered samples bounded and emits
  monotonic non-overlapping chunks; decoded sample values may differ by one LSB through
  Symphonia's float round-trip.
- **Short-clip language inheritance**: detection chunks shorter than 3 seconds inherit the
  nearest reliable (left, then right) chunk's language with source `inherited`; when no
  reliable neighbour exists they fall back to their own model-reported language. Caller
  `policy.language` overrides every utterance with source `caller` and confidence `1.0`.
  Detected confidence is also `1.0` for now because ASR models report a language without a
  calibrated score; issue #133 will supply real audio-language-detection confidence.
- **Earshot on synthetic fixtures**: `generate_speech_like` can produce long synthetic
  signals that earshot intermittently classifies as silence, and onset detection after
  silence is frame-quantized. Tests repeat a one-second speech-like cycle for long
  continuous speech and allow frame-scale boundary tolerance while still asserting exact
  offsets relative to the original recording and contiguous chunk samples. This is a
  fixture/detector characteristic, not a segment-edge overlap or gap.
