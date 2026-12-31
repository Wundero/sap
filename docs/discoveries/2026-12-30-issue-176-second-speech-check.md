# Issue #176 loudness second speech check

## Findings

- **Loudness second check supplements partial earshot coverage.** `sap-audio::loudness`
  ports Hex's floor/window criteria: 20 ms frames, 100 ms windows, quietest 10% floor,
  raised-floor gate at `-45 dBFS`, `4 dB` margin, 300 ms runs, and 75% loud frames. It
  returns segments rather than a boolean. `ChunkedTranscriber` always finishes the
  loudness pass and subtracts earshot chunk ranges; only uncovered loudness pieces at least
  as long as `min_run_ms` are transcribed, marked uncertain, and reported as disagreement
  ranges. Earshot-heard audio is not re-transcribed or filtered.
- **Local degraded-pilot measurement (manual):** 15 `eval-data/audio` clips × 13
  degradations (quiet -10/-20/-30/-40 dB, distant low-pass -12/-20 dB, fan -30..-45 dBFS,
  combined fan+quiet; 195 clip-variants). Raw earshot detector overlap with the clean
  earshot reference ranged 6.9%–99.8% (e.g. quiet-30 dB 86.7%, quiet-40 dB 62.8%,
  fan-35 dBFS 54.4%, fan-35 dBFS + quiet-20 dB 6.9%). After supplementing uncovered
  regions, zero additional loudness chunks were admitted on this grid: every loudness run
  fell inside already-covered earshot chunks, and the remaining losses are low-floor quiet
  variants below the raised-floor gate or fan SNR too low for 4 dB runs. Synthetic
  no-speech checks were 0/16 false triggers. A synthetic partial-earsspeech + 400 ms
  raised-floor quiet gap test recovers the gap (2 model chunks vs 1, one disagreement).
  This is a tuning/data blocker, not a measured tuning result.
- **Bounded recording memory is preserved.** `ChunkedTranscriber` feeds
  `StreamingLoudnessDetector` during the existing earshot pass, which keeps only one float
  per 20 ms frame. If earshot emitted no chunks and loudness found runs, it re-decodes the
  encoded input in a second streaming pass and extracts only planned chunks; there is no
  second full decoded PCM copy. Earshot results are untouched when earshot hears speech.
- **Stock phrases are filtered only for second-check-only audio.** The narrowed list
  matches whole text on letters/digits case-insensitively and keeps only clear invented
  thanks-for-watching phrases ("Thank you." family). Plausible replies such as "Okay.",
  "Bye", "Thanks", and "You" are kept and review-flagged; "Yes" and "no" are intentionally
  kept too, with exact 300 ms short-reply geometry covered by tests.
- **Disagreements feed #135 and result metadata.** Second-check utterances get
  `FlagReason::UncertainSpeechDetection` and stay flagged through `ReviewFlagTranscriber`;
  `review-report --thresholds` treats them as flagged. Transcripts report
  `skipped_audio_ms`, `speech_disagreements`, and `second_check_model_ms` (extra model time spent
  on second-check audio) and log the extra model time and audio durations without content.
- **Live sessions share the check where earshot applies.** Non-streaming `LiveSession`
  windows use the same `check_pcm_speech` earshot-then-loudness helper and report skipped
  time/disagreements on provisional transcripts. Only windows below the `-80 dBFS` absolute
  silence floor are skipped; quiet-room windows that earshot misses are forwarded unchanged.
  Metadata is applied only after transcription succeeds, so retries do not duplicate
  disagreement ranges or skipped time (disagreement insertion is also deduplicated).
  Streaming live sessions forward every window to the model directly and do not drop
  silence, so there is no earshot gap to recover; stock filtering intentionally does not run
  there.
- **Loudness geometry fixes:** voiced segment end uses `frames_end.min(levels.len())` so
  the last loud window frames are included in reported disagreement ranges; the minimum
  frame bound is `WINDOW_FRAMES + run_frames - 1`. Exact-duration and 300 ms short-reply
  geometry tests cover this.
- **`skipped_audio_ms` means not covered by retained transcription chunks.** Silence and
  dropped stock phrases count as skipped; audio sent to ASR and retained does not.

## Validation and manual follow-up

- Unit tests cover steady noise, typing, knocks, noisy speech, short yes/no replies,
  stock-phrase filtering, earshot-heard speech unchanged, configurable thresholds, skipped
  time/disagreement ranges, extra model time presence, review flag preservation, and config
  parsing/validation.
- **Tuning blocker:** not measured here: real quiet/distant/noisy recording speech recall
  before/after, false transcribe rate on real typing/knocks, and real extra model time.
  Those require corpus audio and model services; keep defaults conservative and follow the
  dev-data (`tuning`) checklist in `docs/qa-calibration.md` before changing them.
- The synthetic processing fixtures use filtered white-noise bursts because earshot can
  classify raw white noise above about `-35 dBFS` as speech at stream onset.
