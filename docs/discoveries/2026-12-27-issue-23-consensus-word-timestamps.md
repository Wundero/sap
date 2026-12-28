# Consensus word timestamps (issue #23)

- **`Word.estimated` marks approximated times**: Qwen3-ASR has no token timestamps and
  spreads words uniformly across the window, so its words carry `estimated: true`;
  Parakeet/Whisper words with token times carry `estimated: false`. The field defaults to
  `false` during deserialization so saved ASR-eval captures from before this change still
  load. It is serialized in API transcripts and reflected in the manual OpenAPI schema and
  generated SDK artifacts.
- **ROVER decouples text from timing**: the winning text/confidence still comes from
  weighted word voting, but the slot timing comes from the highest-weight/confidence
  non-estimated vote in the slot (preferring the winning word variant). If any real-timed
  model contributed to the slot, consensus output is not marked estimated even when Qwen
  won the text vote.
- **Estimated-only words use interpolation, not a forced aligner**: no forced aligner is
  present in the workspace, so runs of estimated-only words are evenly placed between the
  previous timed word's end and the next timed word's start, or between the timeline edge
  and the nearest timed word. A final monotonic pass clamps starts/ends so consensus word
  times never go backwards or overlap, including when different models contribute
  conflicting real timings. Primary-only single-model transcripts bypass ROVER and remain
  marked estimated.
