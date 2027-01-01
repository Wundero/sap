# Issue #177 invented model output filters

## Findings

- **Filters run on raw per-segment model output.** `FilteredTranscriber` wraps each ASR
  stage before ROVER/chunk merging and before find/replace; `ChunkedTranscriber`,
  `MultiModelTranscriber`, live provisional/streaming sessions, rolling corrections, and
  the worker also apply the same filter defensively. Filtering is idempotent, so duplicated
  layers count a removal once.
- **Prompt echoes only match whole-segment term-list shapes.** Normalization mirrors Hex's
  token folding for wrapper prefixes, separators, punctuation, and CJK spacing. A segment
  is removed only when its whole text is the full keyterm list, a start/end run of at least
  two terms, or one term repeated at least twice. A single spoken keyterm once is kept.
- **Subtitle credits are a language data file and end-only.** Entries live in
  `crates/sap-processing/data/subtitle_credits.json` grouped by language. Matching folds
  Unicode case and diacritics like Hex, removes only a trailing suffix (plus trailing
  separators), and keeps the same phrase mid-sentence or followed by speech. Turkish and
  Norwegian "thanks for watching" entries are marked `requires_no_speech_evidence`; they
  are removed only for second-check-only segments or utterances already flagged
  `uncertain_speech_detection`.
- **Whisper edge trimming.** Shared `sap-audio::io::trim_near_silent_edges_with_offset`
  trims 20 ms RMS frames below `-60 dBFS` to 0.5 s margins around speech, returns empty
  samples with original duration for all-silent input, and reports the leading trim offset.
  Candle native Whisper and `onnx-whisper` add that offset to segment/word/token times
  while preserving original duration; `onnx-whisper` skips the engine for all-silent input.
  Edge trimming is model-side audio preprocessing and stays enabled independently of
  `filter_invented_text` (documented decision).
- **Alignment and flags.** Credit deletion uses the shared text-edit engine; surviving
  words, word times, contested spans, and keyterm offsets stay aligned (keyterms inside
  removed text are dropped). Prompt echo clears the utterance text/words/keyterms and keeps
  a flagged empty tombstone with its original time range. Removed utterances get
  `prompt_echo` or `subtitle_credit` and `flagged_for_review: true`; transcript totals are
  in `invented_text_removed` (`prompt_echo`, `subtitle_credit`).
- **Never silent, never text in logs.** Logs emit only counts and reason fields. Audit
  records include the effective `filter_invented_text` flag on ASR records; when removals
  occur, worker and live session audit records update ASR parameters with
  `invented_text_removed` counts and reason keys (never transcript text). Live audits use
  session-wide totals across tracks, not last-track/reconnect cumulative values.
- **Live streaming turn outputs are filtered before cloning.** Filtering happens before
  `new_utterances` completed-turn clones are returned to rolling correction/fast
  utterances, so prompt echoes and credits cannot leak into correction windows.
- **Real-sentence credits gated.** Chinese viewer-thanks/completion lines (`谢谢观看`,
  `未完待续`, etc.) and Russian `Продолжение следует` now require no-speech evidence,
  alongside Turkish/Norwegian thank-you-for-watching entries; same tests keep real speech
  ending in those phrases.
- **Filter identity is data-derived.** `filter_identity_version` hashes the embedded credit
  data plus prompt-echo rule version so credit-list edits invalidate saved ASR stages.
- **ROVER deduplicates counts/flags.** Counts take the maximum per field across hypotheses
  (no double count for one removed segment); removal flags are unioned across matched
  contributing hypotheses and documented.
- **Tombstone ordering preserved.** `finalize_segment` flushes merged real parts around
  flagged empty prompt-echo tombstones instead of appending all tombstones at the end.
- **Config off switch.** `filter_invented_text` (TOML `[worker]` or
  `SAP_FILTER_INVENTED_TEXT`, default `true`) disables model wrappers, `ChunkedTranscriber`,
  worker/session defensive filters, and corrections. Model identity includes the filter
  flag so saved ASR segments are not reused across a setting change.
- **ROVER/review preservation.** ROVER sums per-model removal counts and preserves
  `prompt_echo`/`subtitle_credit` flags on merged utterances; `ReviewFlagTranscriber` now
  preserves those flags alongside `uncertain_speech_detection`.

## Synthetic no-speech evaluation before/after

Deterministic tooling check (`sap-processing` test
`no_speech_audio_evaluation_reports_text_before_and_after_filter`) runs a stub model over
noisy no-speech audio only the loudness second check admits. No real model weights or
corpus audio were used.

| Case | Filter off output | Filter on output | Flag / count |
| --- | --- | --- | --- |
| Prompt echo (keyterm `alpha`) | `alpha alpha` | empty | `prompt_echo`, `invented_text_removed.prompt_echo = 1` |
| Subtitle credit | `Hello. Subtitles by the Amara.org community` | `Hello.` | `subtitle_credit`, `invented_text_removed.subtitle_credit = 1` |

## Validation

- Unit/integration coverage: prompt echo shapes; single spoken keyterm kept; real "Thank
  you." kept; trailing credit removed with aligned words/times/keyterms; mid-sentence credit
  kept; real-sentence Turkish/Norwegian/Chinese/Russian credit gating; config off switch;
  Whisper trim offset/timestamps and all-silent consistency; recording worker + ASR-scoped
  audit counts/filter flag without text; ROVER/review counts dedupe and flag preservation;
  live streaming completed-turn filter; non-streaming live; rolling correction filtering;
  tombstone chronological order.
- `cargo test -p sap-domain -p sap-processing -p sap-audio`, targeted `sap-server` unit and
  DB tests (`sap_test_177`), SDK generation/tests/typecheck/lint, fmt and clippy on touched
  packages.

## Manual follow-up

- Real model measurements are still required on no-speech audio: Whisper/Qwen/Cohere
  prompt echo and subtitle-credit false-removal rates, second-check real-sentence credit
  removals, and Whisper trim speech-recall/false-positive rates. Tune the `-60 dBFS` trim
  threshold and `0.5 s` margin only on `tuning`-allowed `dev` audio.
- Review subtitle credit language lists and real-sentence classifications with native
  speakers before relying on them in production.
