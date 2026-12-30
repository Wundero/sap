# Multi-model ASR and ROVER reconciliation

The worker can call all three ASR model services concurrently and merge recognized words
with weighted ROVER voting.

## Models and defaults

| Model | Service | Default weight | Languages | Role |
|---|---|---:|---|---|
| Qwen3-ASR | shared Rust GPU worker (`transcribe_cpp`) | `1.0` | 30 languages, including `en`, `zh`, `hi`, `ko` | Multilingual primary |
| Parakeet-TDT | `services/onnx-parakeet` | `1.0` | 25 European languages; no `zh`, `hi`, or `ko` | Fast European tertiary |
| Whisper large-v3 | `services/onnx-whisper` | `0.8` | 99 languages | Lowest-weight secondary |

Each HTTP transcriber declares its model's supported language codes through
`Transcriber::supported_languages()`. The lists live beside ROVER in
`crates/sap-processing/src/rover.rs` (`QWEN3_LANGUAGES`, `PARAKEET_LANGUAGES`,
`WHISPER_LANGUAGES`). When the request names a language the model does not support, the
multi-model transcriber skips that call instead of sending audio it cannot transcribe.

Legacy HTTP sidecar slots configure URLs with `SAP_ASR_PRIMARY_URL`,
`SAP_ASR_TERTIARY_URL`, and `SAP_ASR_URL` (secondary), with weights
`SAP_ASR_PRIMARY_WEIGHT`, `SAP_ASR_TERTIARY_WEIGHT`, and `SAP_ASR_SECONDARY_WEIGHT`.
Model manifests and `[pipeline]` replace this fixed wiring; GPU speech models use
`backend = "transcribe_cpp"` in the shared Rust GPU worker (see
[model-registry.md](model-registry.md)). If only one model is configured it is used
directly.

The older `vllm-qwen3-asr` Python service is removed; Qwen3-ASR GGUF files are hosted
through the model registry with checksum verification. Qwen3-ASR and Parakeet-TDT have
comparable public benchmark results: Qwen3-1.7B reports
4.90 FLEURS and 8.55 MLS (Qwen model card), while Parakeet v3 reports 4.48 average FLEURS
across English/Spanish/French and 1.93 LibriSpeech-clean (NVIDIA model card). Whisper
large-v3 reports 5.27 FLEURS, 8.62 MLS, and 10.77 CommonVoice in the Qwen comparison table,
so it receives the lower 0.8 weight. The weights are starting points and should be tuned
on a development corpus.

## Expected languages

A processing policy on jobs, sessions, recordings, and retry requests can limit automatic
language detection to the languages a speaker may use:

```json
{ "expected_languages": ["en", "es-MX"] }
```

`expected_languages` accepts 1 to 100 known ISO 639-1/BCP 47 tags. At the acceptance
boundary, API requests and worker/session policy loads canonicalize every entry to its
lowercase primary subtag and deduplicate in first-seen order before storing or forwarding:
`en-US`/`EN_us`→`en`, `es_MX`→`es`, `iw`→`he`, `jw`→`jv`, `fil`→`tl`, `nb`→`no`, and
additionally `cmn`→`zh`. Malformed, whitespace-padded, empty, oversized, or unknown codes
are rejected with an `expected_languages` error. A single `language` hint takes precedence:
when `language` is set, the list is ignored and no model receives it. Results without a
list are unchanged.

The normalized canonical-primary list is sent to the GPU worker and passed through the
pinned `transcribe-cpp` fork's `allowed_languages` option. The fork's
`src/transcribe-allowed-languages.cpp` canonicalizes requested codes to lowercase primary
subtags with aliases (`iw`→`he`, `jw`→`jv`, `in`→`id`, `ji`→`yi`, `nb`→`no`, `fil`→`tl`)
and matches model codes by canonical primary subtag, so the forwarded canonical list is
accepted without loss; it rejects empty/NULL entries and ignores codes a model does not
know. Per-family support is mapped in `crates/sap-processing/src/expected_languages.rs`:

| Family | Mode | What the list does |
| --- | --- | --- |
| Whisper (GPU fork and native Candle), Qwen3-ASR, Cohere Transcribe 2 | `Pick` | Restricts the model's language choice to the list; GPU fork and native Candle Whisper report `language_evidence.allowed_mass` (share of language score inside the list) and `fallback_used` |
| Parakeet, Granite Speech 5 CTC (including `granite`, `granite_speech`, `granite_speech_nar`) | `Script` | Masks letters from writing systems the listed languages do not use; evidence has `allowed_mass: null` |
| Everything else | `Unsupported` | Ignores the list and appends a warning such as `canary does not support expected_languages; expected_languages ignored` |

Legacy HTTP sidecar transcribers and live streaming paths report that they ignore
`expected_languages` (for example `live streaming does not support expected_languages;
expected_languages ignored`) because those protocols carry only a single language hint.
Unsupported families, HTTP sidecars, and streaming keep their existing output other than
the warning. Native Candle Whisper applies the list using its tokenizer language tokens;
English-only checkpoints that cannot apply a list report an ignored warning.

Supported `Pick` models record `Transcript.language_evidence` with `allowed_mass`,
`fallback_used`, and `low_score`. A model that knows none of the listed codes runs plain
auto without restricted-pick evidence (matching the fork), and `Script` models record an
evidence object with `allowed_mass: null`. Unsupported models, streaming paths, and
English-only Candle Whisper ignore-warnings omit `language_evidence`. Initial review
thresholds are the upstream fork defaults (Whisper `0.7`, Qwen3/Cohere `0.9`) and are not
yet tuned on SAP's own data; low scores set the existing `flagged_for_review` flag on the
transcript's utterances so they feed the review-flag work in #135. These thresholds and the
choice of fallback need measurement on `dev` data that allows `tuning` (see
[qa-calibration.md](qa-calibration.md)); do not treat the defaults as calibrated.

Issue #133's detector and #134's router are not on this branch. Their integration seam is
`TranscribePolicy::effective_expected_languages()` for the effective list and
`LanguageEvidence::low_score` for routing speech outside the list to "something else"
instead of trusting a forced listed language. The worker deliberately does not set the
fork's `fallback_language`, because a fallback would still force a listed language. Until
those pieces land, the transcript carries the chosen listed language plus the evidence and
review flag for downstream handling.

The fork is pinned by `[patch.crates-io]` to
`anomalyco/transcribe.cpp@e5570b1e4584eacfb075d245366dc22a940e0f6e` and recorded in
[THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md), including the plan to drop the patch
once upstream includes `allowed_languages` (or after a manual fork-vs-minimal-patch
decision). The fork also changes Parakeet, Cohere, and Metal code, so compare it with
plain `transcribe-cpp` 0.6.0 on the local corpus before production GPU rollout.

## Keyterms and prompts

A processing policy (on jobs, sessions, recordings, and retry requests) may include:

```json
{
  "prompt": "A clinical intake conversation.",
  "keyterms": ["CBT", { "keys": ["CBT", "see BT"] }],
  "find_replace": [
    { "key": "CBT", "value": "Cognitive Behavioral Therapy", "replace": true, "keys": ["see BT"] },
    { "key": "cf.", "value": "compare", "replace": false }
  ],
  "mode": "legal",
  "filter_filler_words": true,
  "speaker_labels": { "customer-123": "Clinician" },
  "replace_labels_in_transcript": true,
  "channel_speakers": [
    { "speaker_ids": ["customer-123"], "speaker_labels": { "customer-123": "Channel 0" } }
  ]
}
```

`prompt` is a short scene-setting description (at most 512 characters). `keyterms`
are correct spellings, optionally grouped as alternate spellings of one term: at most
128 entries, 128 characters per spelling, and 2048 characters total. Every detected
keyterm spelling is returned per utterance in `keyterms[]` with canonical `key`,
`value`, character `start_index` / `end_index`, `confidence`, and `replaced: false`.
Prompt, keyterms, and generated guidance are patient data and are never logged,
echoed in errors, or included in transcript warnings.

| Model path | Keyterms | Prompt |
| --- | --- | --- |
| Qwen3-ASR (GPU `transcribe_cpp` or Qwen sidecar) | supported as context guidance / GPU vocabulary | supported |
| Whisper on the GPU `transcribe_cpp` fork | supported as audio-checked `vocabulary` | supported |
| Parakeet-TDT / RNN-T on the GPU `transcribe_cpp` fork | supported as audio-checked vocabulary with Parakeet rescoring | unsupported (warns) |
| Cohere Transcribe 2 and GPU families without `Feature::Vocabulary` / `Feature::ContextPrompt` | unsupported (warns) | supported only when the model advertises `Feature::ContextPrompt` |
| ONNX Whisper/Parakeet HTTP sidecars and native Candle Whisper | unsupported (warns) | unsupported (warns) |
| Stateful live streaming (WebSocket) | unsupported (warns) | unsupported (warns) |
| Windowed live sessions | same as the configured model path above | same as the configured model path above |

The GPU worker probes each loaded model's runtime feature bits rather than trusting
its manifest label: models that ignore keyterms still append a warning such as
`{model} does not support keyterm biasing; keyterms ignored`, and Parakeet (which has
no prompt slot) warns `{model} does not support prompts; prompt ignored` instead of
sending the prompt. Flattened keyterms are canonical spellings first, then alternate
spellings, deduplicated in order. The pin also gives `transcribe_cpp` Parakeet
vocabulary rescoring: in the fork, each term is scored against the same audio as the
heard words (TDT rescoring after greedy decode, RNN-T vocabulary-tree branching) and
replaces the span only when its score plus boost wins; results without keyterms are
unchanged. The fork's default boost (1.5) is not tuned on SAP data yet; tuning and
plain-vs-fork/no-terms measurements belong with #179 on `tuning`-allowed `dev` data.

Parakeet keeps every keyterm spelling in audio-checked vocabulary; a keyterm group's
alternate spellings are not automatically sounds-like replacements. Sounds-like
spellings are sent only from `find_replace` rules with `replace: true` whose target
term is already a keyterm (for example a rule rewriting a mishearing to the term).
Target matching uses the same Unicode lowercase folding as transcript matching after
trimming the rule key/value, and returns the actual keyterm spelling; an ambiguous
spelling mapped to two different keyterms is refused with a count-only warning.
`replace: false` rules are annotation-only ("warn") and never become Parakeet
sounds-like replacements, because the fork replaces an exact sounds-like spelling
without checking the audio. Models that support vocabulary but not the Parakeet
sounds-like extension ignore those spellings with a count-only warning. Parakeet's
limits are 128 vocabulary terms, 128 UTF-8 bytes per term or spelling, and 256
sounds-like spellings; the worker truncates longer lists in priority order and appends
a count-only warning (never the dropped values). The fork also drops terms longer than
12 SentencePiece pieces or containing characters the model cannot write; those
fork-internal drops are currently silent (not counted in the worker warning) because
native transcribe-cpp logging is disabled in the GPU child so its diagnostics cannot
leak term text.

Live draft hints (`draft_hints`) are bounded untrusted transcript text and are never
passed as Parakeet vocabulary. Non-Parakeet GPU models keep their existing hint
handling. Stateful live streaming (WebSocket) cannot apply keyterms or prompts, so it
appends the ignored warnings alongside `expected_languages`. Windowed live sessions
(non-streaming live windows) send the policy to the configured model path and run
post-processing, so keyterms/prompts apply according to the table above and
unsupported-model warnings pass through. For #134's router, sessions with keyterms can
use Qwen3-ASR, GPU-fork Whisper, or GPU-fork Parakeet; Cohere 2, HTTP ONNX sidecars,
native Candle Whisper, and stateful live streaming ignore them and warn.

`find_replace` rules run on the final reconciled transcript text after model
votes are merged. Matching is literal, case-insensitive, and longest-first, and each
rule supports alternate spellings through `keys`. Rules are limited to 128 entries,
128 characters per key or alternate spelling, 128 alternate spellings per entry,
512 characters per value, and 2048 characters total. A `replace: true` rule rewrites
the text and its word list consistently (merged multi-word replacements span the
first word's start time through the last word's end time; if source words cannot be
aligned with the utterance text, the word list is cleared so published words stay
consistent); `replace: false` leaves text and words untouched. Every match is reported
in the utterance `keyterms[]` with final-text character offsets, `value`, and
`replaced`, whether or not it was rewritten.

`mode` selects a static premade bundle (`pharmaceutical` or `legal`) of prompt,
keyterms, and find/replace rules. When a request also supplies its own fields, the
request prompt fully replaces the mode prompt, keyterms are merged with exact-match
deduplication (mode entries first), and request find/replace entries override a
mode entry with the same `key` in place while other mode entries pass through.
Unknown modes are rejected by generic validation errors that do not echo the supplied value,
and merged mode fields are validated against the same keyterm and find/replace limits.

`filter_filler_words` defaults to `false`. When enabled, a final pass removes
standalone filler words such as `um`, `uh`, `erm`, and `hmm` after find/replace
rewrites, updating text and word lists consistently. Lists are per-language
(English, Mandarin, Hindi, Korean, Spanish, and French) and conservative:
meaningful words with common non-filler senses such as `like` and longer words
containing a filler as a substring (`umbrella`) are preserved. Languages
without a list are left unchanged. Keyterm and find/replace matches are remapped
into final-text offsets after filler removal; matches whose span covers a removed
filler are dropped rather than published with stale values.

Speaker policies resolve matched speaker identities from the speaker store. `speaker_labels`
maps a matched speaker's `external_id` to its output `name`, overriding `display_name`.
`replace_labels_in_transcript` defaults to `true` and rewrites spoken candidate names of
matched speakers to their resolved label using the shared text-rewriting engine; list
entries update utterance text, words, and timestamps together, ambiguous names shared by
speakers with different labels stay unchanged, and `false` disables replacement.
`channel_speakers` overrides speaker settings per channel index (falling back to top-level
settings when a field or channel entry is absent).


## Speech segments and utterance language

`ChunkedTranscriber` streams decoded 16 kHz mono PCM through `StreamingVadDetector`
(earshot) without retaining a second copy of the recording. Speech regions are split at
diarized speaker changes when a diarizer is configured. Without a caller-supplied
language, speech is grouped into detection chunks of about 3–10 seconds; chunk cuts prefer
the last pause that leaves at least 3 seconds on the left (keeping the remainder), then the
quietest 160 ms window within the few seconds before the limit, and finally a hard limit
with about 2 seconds of overlap whose repeated transcript words are removed when results
are joined. Each detection chunk is transcribed and saved as an `asr_segment` result;
neighbouring transcript results in the same language are then merged into utterances up to
`window_ms` (`SAP_ASR_WINDOW_MS`, 30 seconds by default). When the caller supplies
`language`, detection chunking is skipped and speech is segmented directly up to that
configured maximum before transcription. Issue #133 adds the seam for audio language
detection to label detection chunks and join same-language PCM into segments up to the
maximum before ASR. Detected chunks shorter than 3 seconds inherit the nearest reliable
neighbour's language instead of trusting a short-clip guess; a caller-supplied `language`
marks every utterance with source `caller`.

Every utterance carries `language`, `language_confidence`, and `language_source`
(`detected`, `inherited`, or `caller`). Transcript `language` is the language spoken for
the most utterance time, and `languages` lists every language found. Older stored
transcripts without these fields still deserialize with empty/null values. Post-processing
uses each utterance's language (falling back to transcript language for legacy records)
for filler removal and language-aware passes. Since issue #133 audio-language detection is
not yet implemented, detected language confidence is `1.0` when an ASR model reports a
language; caller and inherited languages carry the same certainty until calibrated scores
are available.

## Invented model output filters

Each ASR segment's raw model output is filtered before find/replace and before ROVER
merging or comparison across models. Prompt echoes are removed only when the whole segment
text is the keyterm term list, a run from the list start or end (at least two terms), or
one term repeated; a single spoken keyterm is kept. Trailing subtitle credits are removed
only from the end of a segment using the language-grouped data file
`crates/sap-processing/data/subtitle_credits.json`, so the same words mid-sentence or
followed by real speech are kept. Entries marked `requires_no_speech_evidence`
(Turkish/Norwegian "thanks for watching") are removed only when there is no-speech
evidence (an utterance flagged `uncertain_speech_detection` or a second-check-only
segment); ordinary real speech such as "Thank you." is never removed by this filter.
Whisper backends (Candle native and `onnx-whisper`) trim near-silent leading and trailing
edges below `-60 dBFS` before transcription, keeping about 0.5 s around speech, and return
an empty transcript for all-silent input. Trimming preserves the original timeline offset
in segment/word/token times and original audio duration. Edge trimming is model-side
audio preprocessing and stays enabled independently of `filter_invented_text`, which
controls output-text filtering and second-check filtering.

Removed text is removed with the shared text-edit engine so remaining words, timestamps,
contested spans, and keyterm offsets stay aligned. Each removal flags the utterance with
`prompt_echo` or `subtitle_credit` (and `flagged_for_review: true`), increments transcript
`invented_text_removed` counts, and updates ASR model audit record parameters with the
effective `filter_invented_text` flag plus `invented_text_removed` counts/reason keys only;
logs contain counts and reasons, never transcript text. ROVER deduplicates counts per
field by maximum across hypotheses and unions removal flags across matched contributing
hypotheses. Recordings, live non-streaming and streaming provisional transcripts, and
rolling-correction re-transcriptions apply the same filters. The global config switch
`filter_invented_text` (TOML `[worker]` or `SAP_FILTER_INVENTED_TEXT`, default `true`)
turns all filters off, including second-check filtering.

## Loudness second check

Earshot chunks are supplemented by the loudness second check on regions they do not cover:
recordings subtract earshot chunk ranges from loudness runs (keeping only uncovered pieces
at least the configured minimum run length), and live windows use the same check when
earshot hears nothing. Loudness estimates the steady background from the quietest tenth of
100 ms windows (five 20 ms frames). A background floor below `-45 dBFS` is treated as a quiet room and keeps the
existing earshot-only behavior, so knocks in a quiet room are ignored. Over a raised floor,
a run of at least 300 ms of windows at least `4 dB` above the floor and with at least 75%
of 20 ms frames themselves above the floor is kept. This rejects steady noise, typing, and
short knocks while keeping short replies such as "yes" and "no".

Audio kept only by the second check is transcribed and marked with
`FlagReason::UncertainSpeechDetection` (`flag_reasons` includes
`uncertain_speech_detection` and `flagged_for_review` is `true`). Only clear whole-result
hallucinations ("Thank you." and similar thanks-for-watching phrases) are dropped, and only
for second-check-only audio; plausible short replies such as "Okay.", "Bye", "Thanks", and
"You" are kept and flagged for review, and audio earshot heard speech in is never filtered.

Recordings always finish the loudness pass, add second-check chunks only for uncovered
runs, and report skipped time and loudness disagreement ranges in the transcript; live
non-streaming sessions apply the same shared check per published window and report them in
the provisional transcript. Live windows are only skipped when truly below the `-80 dBFS`
absolute silence floor; quiet-room windows that earshot misses are still forwarded to the
model unchanged rather than dropped. Streaming live sessions send every audio window to the
model and do not drop silence. `skipped_audio_ms` counts audio not covered by retained
transcription chunks (silence and dropped stock phrases count as skipped; audio sent to ASR
and kept does not). Thresholds are configurable under `[worker.second_check]` or
`SAP_SPEECH_SECOND_CHECK_*` (see [platform-configuration.md](platform-configuration.md)).

**Tuning blocker:** the default thresholds are Hex's starting points, not calibrated on
real recordings. A local pilot run (15 clips, 13 degradations) found raw earshot recall of
6.9–99.8%, zero synthetic false triggers, and no uncovered loudness runs to add because the
raised-floor/SNR criteria did not fire outside earshot coverage on that grid; quiet/distant
low-floor variants remain below the raised-floor gate. Before relying on the defaults,
measure quiet, distant, and noisy speech recall before/after, false transcriptions on
steady noise/typing/knocks, and extra model time on `dev` data that allows `tuning`; keep
thresholds conservative until then. See the checklist in
[qa-calibration.md](qa-calibration.md#manual-calibration-checklist).

## Voting

The transcriber runs configured models concurrently. Consensus language is chosen by
weighted language vote: reported language tags are normalized to their base code (for
example `zh-CN` and `zh` are the same language), and a model never votes when its reported
language is outside its declared supported languages. Hypotheses are only merged within the
consensus detected language, so a model that returns words from another language cannot
inject them into the transcript. A model whose reported language is missing can still merge
when it declares support for the consensus language (unrestricted models always qualify).

Successful hypotheses are aligned using normalized alphanumeric text and weighted
Levenshtein alignment. Space-delimited scripts are aligned by word; scripts without spaces
between words (Han, kana, Thai, Lao, Khmer, Myanmar, and Tibetan) are split into character
tokens for alignment. Regrouping preserves whether tokens had whitespace between them, so
mixed-script words stay together, Han/kana text rejoins without spaces, and explicit
separators in space-using scripts such as Thai and Lao are retained.
Each aligned slot sums model weights per token variant; the highest-weight variant wins,
with confidence breaking ties. A token proposed by any model is retained so consensus stays
inclusion-biased; this single-model-word policy is intentional and tested. A failed or
unsupported-language model attempt is omitted while remaining successes still produce a
transcript; all models failing fails the work attempt.

Primary ASR has no token timestamps, so its timestamps are distributed across decoded audio
duration and marked `estimated: true` before voting. Secondary/tertiary token timestamps are
used directly and marked `estimated: false`. Consensus takes a word's timing from a
real-timestamped vote in the slot whenever one exists, even if another model won the text
vote. Words with only estimated timings are placed between their neighbouring timed words
(or the audio bounds at the edges), and final word times are clamped to stay monotonic and
non-overlapping.

Qwen3 returns generated token log-probabilities, which are converted to per-word confidence.
Parakeet returns token log-probabilities through sherpa-onnx and converts them per token.
The sherpa-onnx Whisper decoder does not expose log-probabilities, so Whisper tokens carry
a placeholder confidence value. Word-confidence availability comes from backend/model
manifest capability metadata (`[capabilities].word_confidence` in model manifests and the
model metadata exposed by direct clients), not from the model name: the same model can
differ by runtime (for example Qwen on vLLM versus the #146 shared GPU `transcribe-cpp`
backend). Backends without that capability must declare `word_confidence = false` and
their placeholder confidences are treated as unknown. ROVER preserves unknown confidence
instead of defaulting it to `1.0`. Confidence breaks equal-weight voting ties when known;
model weights remain the primary ranking signal because confidence calibration differs
between model families.

## Forced word alignment foundation

The processing crate defines the model-agnostic alignment contract (`Aligner`), a
language-routing/concurrency-limited `AlignerRouter`, and `AlignedTranscriber`, which wraps
ASR slots inside `ChunkedTranscriber` before voting and chunk joining. The wrapper only
calls an aligner when an utterance has `estimated: true` words in a language some configured
aligner declares; timed models make no alignment requests. Aligned units are matched to
existing word IDs by normalized text (character-level units combine into a word span),
clamped inside the utterance, and made monotonic; post-processing applies the same
normalization after find/replace and filler removal.

`[[pipeline.alignment]]` accepts one or more model manifests with the `alignment` stage and
routes each utterance to the first slot whose manifest/factory declares the language, so
per-language or multi-model adapters can be added without redesign. Alignment manifest
slots participate in checksum verification, compliance filtering (an unpermitted slot is
dropped and estimated times remain), and model audit records with purpose `alignment`.
No concrete aligner adapter ships on this branch: Qwen/Cohere aligner support is blocked
until #141/#146 add alignment-capable shared worker support, so Qwen segments continue to
carry `estimated: true` today.

`align_words: false` in a job, session, or recording policy disables alignment for that
caller. Failures or timing/text mismatches keep the original estimated times, add a
generic sanitized transcript warning (distinguishing partial from total failure), and
record failed alignment provenance without echoing internal errors or caller text.
Aligners run under a shared semaphore so future external adapters cannot execute
unbounded concurrent inference. Storage-source transcription is disabled while an aligner
is configured because alignment needs local audio bytes.

## Agreement scores and review flags

Each utterance carries `agreement_score`, `confidence_score`, `flagged_for_review`,
`flag_reasons`, and `contested_spans`. Multi-model agreement still uses
`agreement_score`: two participating models are scored by word error rate,
`quality = max(0, 1 - WER)`, and three or more are scored by the mean per-word vote
margin, where a word's margin is the winning vote weight divided by the total weight of
all participating models in that language, so a word proposed by only one model lowers the
score.

A result with only one contributing model (for example a single configured model, one
surviving success, or one model after language filtering) keeps `agreement_score: null`
and is instead scored by `confidence_score`. That score combines mean word confidence,
language confidence, repetition (adjacent repeated words and repeated 2–3 word phrases),
and character-rate plausibility for the utterance duration (ignored for clips shorter than
500 ms), taking the minimum of the known signals.

Word confidence is represented explicitly as unknown when the backend/model capability is
unavailable, when calibration conservatively disables `word_confidence_available`, or
when the words have no confidence values. In that case `confidence_score` is `null` and
`flag_reasons` includes `unknown_word_confidence`, but unknown word confidence alone does
not set `flagged_for_review`; no numeric certain score is synthesized from the remaining
signals. Models without confidence values and missing values are never treated as `1.0`.

Language confidence and model-specific calibration are configured per model with
`[worker.confidence.models."<model>"]` (see
[platform-configuration.md](platform-configuration.md)); manifest
`capabilities.word_confidence` controls whether word confidence is available per
backend/runtime. For #146 `transcribe-cpp`, set that capability on each runtime manifest
only when the runtime actually emits calibrated token confidence. The calibration applies
to single-model paths and to multi-slot declarative model pipelines built with the server
configuration; `SAP_QA_FLAG_THRESHOLD` / `worker.qa_flag_threshold` sets the default
threshold, and `policy.qa_flag_threshold` overrides the review threshold for a request.

An utterance is flagged for review when its agreement score (ROVER) or known confidence
score (single model) is below the effective threshold, or from known single-model signals:
uncertain language, repetition, implausible text length, or a truncation warning (such as
a chat completion stopping at `finish_reason = "length"`). `flag_reasons` explains the flag
with `low_agreement`, `low_word_confidence`, `uncertain_language`, `repetition`,
`implausible_text_length`, `truncated_output`, or `unknown_word_confidence` (the last is
informational when word confidence is unavailable even if the utterance is not flagged).
Low-confidence and repeated words are marked as uncertain runs
in `contested_spans` with the same word indices, start/end milliseconds, text, and mean
word confidence in `margin`; post-processing rewrites and filler removals remap or drop
those spans together with the edited words. Multi-model words with margin below `0.6` form
contested spans; runs separated by fewer than two words are merged and single-word runs
are treated as noise. See [qa-calibration.md](qa-calibration.md) for the manual
calibration workflow and flag comparison report.

The shared processing pipeline decodes encoded input once to 16 kHz mono WAV and shares it
with ASR and optional diarization; workers decode once when speaker matching is configured
and reuse that borrowed canonical WAV for ASR, diarization, and speaker embedding clips.
Long recordings still hold one full decoded WAV in memory plus a transient request/clip
copy (~2x decoded size, ~700 MB for 3 hours at 16 kHz mono PCM16).

## Resumable stages

Workers persist intermediate stage results in Postgres keyed by job, stage, and segment
index, together with the audio metadata, effective policy, and model identities that
produced them. Each completed `asr_segment` detection chunk is saved before the next chunk
starts, so a retry skips chunks that already have a matching saved result and resumes from
the first missing one. Stage keys include the segmentation version and a hash of the
diarized speaker boundaries, and the stage name changed from `asr_window` to
`asr_segment`, so results saved under the old fixed windows are not reused. Diarization
runs before transcription so speaker changes can split speech chunks; completed
diarization turns are saved too, so retries after an ASR failure do not call diarization
again. Saved results whose audio, policy, or model identity differs are ignored and
replaced. Saves are fenced by the work item lease token, so a worker that lost its lease
cannot overwrite newer results. Intermediate stage rows are deleted with their job under
the normal retention policy.

## Evaluation

`crates/sap-asr-eval` scores individual models and consensus on a versioned corpus, by
domain and language. See [eval/README.md](../eval/README.md) for the manifest and workflow.

## Current limits

- ROVER aligns space-delimited text by word and no-space scripts by character; it does not
  do phoneme or lattice voting or use a language model tokenizer.
- Primary-only words and transcripts still carry estimated timings; concrete forced
  aligner adapters are not implemented on this branch (blocked on #141/#146 shared worker
  alignment support). No timing-accuracy, latency, or GPU-memory measurements exist here.
- Model failures are best-effort; there is no per-model circuit breaker yet.
