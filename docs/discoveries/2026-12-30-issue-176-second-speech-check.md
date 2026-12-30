# Issue #176 loudness second speech check

## Findings

- **Loudness second check only runs when earshot is empty.** `sap-audio::loudness`
  ports Hex's floor/window criteria: 20 ms frames, 100 ms windows, quietest 10% floor,
  raised-floor gate at `-45 dBFS`, `4 dB` margin, 300 ms runs, and 75% loud frames. It
  returns segments rather than a boolean so processing can transcribe and report the
  disagreement ranges. Defaults are starting points only, not tuned on a corpus.
- **Bounded recording memory is preserved.** `ChunkedTranscriber` feeds
  `StreamingLoudnessDetector` during the existing earshot pass, which keeps only one float
  per 20 ms frame. If earshot emitted no chunks and loudness found runs, it re-decodes the
  encoded input in a second streaming pass and extracts only planned chunks; there is no
  second full decoded PCM copy. Earshot results are untouched when earshot hears speech.
- **Stock phrases are filtered only for second-check-only audio.** The list matches whole
  text on letters/digits case-insensitively, so "Thank you." / "Okay." are dropped for
  noise-only audio while earshot-heard speech keeps real replies. "Yes" and "no" are
  intentionally not stock phrases and short replies are kept by the 300 ms run rule.
- **Disagreements feed #135 and result metadata.** Second-check utterances get
  `FlagReason::UncertainSpeechDetection` and stay flagged through `ReviewFlagTranscriber`;
  `review-report --thresholds` treats them as flagged. Transcripts report
  `skipped_audio_ms`, `speech_disagreements`, and `second_check_model_ms` (extra model time spent
  on second-check audio) and log the extra model time and audio durations without content.
- **Live sessions share the check where earshot applies.** Non-streaming `LiveSession`
  windows use the same `check_pcm_speech` earshot-then-loudness helper and report skipped
  time/disagreements on provisional transcripts. Streaming live sessions forward every
  window to the model directly and do not drop silence, so there is no earshot gap to
  recover; stock filtering intentionally does not run there.

## Validation and manual follow-up

- Unit tests cover steady noise, typing, knocks, noisy speech, short yes/no replies,
  stock-phrase filtering, earshot-heard speech unchanged, configurable thresholds, skipped
  time/disagreement ranges, extra model time presence, review flag preservation, and config
  parsing/validation.
- Not measured here: real quiet/distant/noisy recording speech recall before/after, false
  transcribe rate on real typing/knocks, and real extra model time. Those require corpus
  audio and model services; tune thresholds only on `dev` data that allows `tuning`.
- The synthetic processing fixtures use filtered white-noise bursts because earshot can
  classify raw white noise above about `-35 dBFS` as speech at stream onset.
