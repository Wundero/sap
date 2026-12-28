# Silent audio windows (issue #22)

- **All-empty hypotheses are successful empty transcripts**: when at least one hypothesis is
  provided and every one has no recognized words, `rover_vote_hypotheses` returns a final
  transcript with no utterances instead of an error. An empty hypothesis list still errors,
  as does a non-empty list whose words are all filtered out by language support/consensus;
  `MultiModelTranscriber` continues to fail when every model call returns an error.
- **Silent windows skip model calls**: `ChunkedTranscriber` runs the earshot VAD over each
  decoded window before WAV encoding and model dispatch, reusing the same detector used for
  silence-aware chunk boundaries. Windows without detected speech produce no utterances and
  never reach the inner single- or multi-model transcriber, while speech windows keep their
  absolute offsets.
- **Test fixtures need detectable speech**: chunked/eval tests that expect model calls use
  speech-like audio repeated per window rather than silence, because silent or synthetic
  non-speech windows are intentionally skipped by VAD.
