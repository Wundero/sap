# Discoveries — PR #163 pressure-aware speech cuts and caller segments

- **Gap timer must wait for true silence**: `SpeechSegmenter` only emits a trailing chunk
  when VAD is not inside speech and has no pending onset; otherwise the timer during the
  next utterance split every repeated 2.7s speech burst into its own chunk. Pauses inside
  the current chunk are now recorded and preferred for cuts.
- **Pause/quiet/overlap cutting**: full chunks prefer the last recorded pause leaving at
  least 3 seconds on the left and keep the remainder for the next chunk; without a usable
  pause the segmenter searches the quietest 160ms window within the few seconds before the
  10s limit; continuous speech falls back to a limit cut with about 2 seconds of overlap.
  Overlap words are removed by timestamp when joining chunk transcripts, so continuous
  recordings keep full audio coverage without duplicated words.
- **Caller language skips detection chunking**: detection chunks are a 3–10s language
  detection aid. With `policy.language`, `SpeechSegmenter` uses the configured
  `SAP_ASR_WINDOW_MS` segment maximum directly; auto-language mode still transcribes
  detection chunks and merges same-language results. The code documents the seam for #133
  to join same-language detection-chunk PCM into segments before ASR.
