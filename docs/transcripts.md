# Transcript records

Transcripts are stored in Postgres `transcripts` as canonical JSON content with lifecycle
status `provisional`, `final`, or `superseded`. A transcript belongs to a job, a session,
or both, and may reference the audio object it describes.

- Final async transcription writes one `final` transcript and completes the work item in
  the same transaction.
- Replacing a job's final transcript marks the old row `superseded` before inserting the
  new one. A partial unique index allows at most one `final` row per job.
- `GET /v1/jobs/{job_id}` returns the latest final transcript content when one exists.
- Work-item results now reference the transcript row rather than duplicating transcript
  content.
- Utterances may carry `keyterms` matches (from keyterm detection and find/replace)
  with canonical key/value, character offsets into the final utterance text, detection
  confidence, and `replaced`; find/replace rewrites keep utterance text and word
  timestamps consistent, and transcripts may carry `warnings` when a configured model
  does not support requested biasing. When `filter_filler_words` is enabled, standalone
  disfluencies are removed after find/replace processing and keyterm/find-replace offsets
  are remapped into the final text. Word timings stay ordered, non-overlapping, and inside
  each utterance after find/replace, filler removal, and forced alignment.
- Policies accept `align_words` (boolean, default `true`) to disable optional forced word
  alignment for callers that do not need word timings. When an alignment-capable backend is
  configured and supports the utterance language, estimated words receive real times with
  `estimated: false`; unsupported languages, disabled alignment, or alignment failures keep
  `estimated: true`. Failures add a generic transcript warning (partial vs total failure)
  and a failed `alignment` provenance entry instead of failing transcription.

A matched speaker's `external_id` and `name` come from the speaker store; request
`speaker_labels` override the display name, and optional in-transcript replacement rewrites
spoken candidate names to that label before post-processing while keeping word timings
consistent.

Provisional live transcript writing replaces the current provisional row and is emitted as a recording event; it is not retained as final revision history. When a session's final job completes, provisional rows are marked superseded and the final becomes the current transcript. Re-running transcription marks older final rows superseded and records a new final revision.

## Review metadata

Each utterance serializes review fields in API responses:

- `agreement_score`: number in `[0, 1]` where higher means stronger multi-model
  agreement, or `null` when the utterance was produced by only one contributing model.
  Two-model consensus uses `1 - WER`; three or more models use the mean per-word ROVER
  vote margin.
- `confidence_score`: number in `[0, 1]` for single-model utterances with known word
  confidence, combining word confidence, language confidence, repetition, and text-length
  plausibility. It is `null` for multi-model utterances and when word confidence is
  unknown because the backend/runtime capability is unavailable or confidence is missing,
  never a synthesized high score.
- `flagged_for_review`: `true` when agreement or known single-model confidence is below
  the configured review threshold, or from known single-model signals (uncertain
  language, repetition, implausible text length, truncation warning). Unknown word
  confidence alone does not flag an utterance.
- `flag_reasons`: array of reasons: `low_agreement`, `low_word_confidence`,
  `uncertain_language`, `repetition`, `implausible_text_length`, `truncated_output`,
  `uncertain_speech_detection`, `prompt_echo`, `subtitle_credit`, or
  `unknown_word_confidence`. `unknown_word_confidence` is informational and can appear when
  word confidence is unavailable even if `flagged_for_review` is `false`.
  `uncertain_speech_detection` marks utterances kept only by the loudness second check
  after earshot found no speech and always sets `flagged_for_review: true`. `prompt_echo`
  and `subtitle_credit` mark utterances where invented model text was removed and always
  set `flagged_for_review: true`.
- `contested_spans`: array of `{start_word, end_word, start_ms, end_ms, text, margin}`
  runs from three-model-plus consensus where word margins fell below `0.6`, or uncertain
  word runs from a single model where word confidence was low or text repeated; `margin`
  is the mean vote margin or mean word confidence respectively. Find/replace, name
  replacement, and filler removal remap surviving spans and drop spans whose words all
  disappeared.

Transcripts also report `skipped_audio_ms` (total audio time not covered by retained
transcription chunks: silent windows and second-check stock-phrase results dropped as
invented count as skipped, while audio sent to ASR and kept in the transcript does not),
`speech_disagreements` (ranges where earshot heard nothing but the loudness second check
found speech), optional `second_check_model_ms` (extra model time spent on
second-check-only audio), and optional `invented_text_removed` counts
(`prompt_echo`, `subtitle_credit`) for removed model output. Older stored transcripts
without these fields default to `0`, empty, `null`, and zero counts respectively.

The review threshold defaults to `0.7`, can be set globally with
`SAP_QA_FLAG_THRESHOLD` or `[worker].qa_flag_threshold`, and can be overridden per job or
recording policy with `qa_flag_threshold` in `[0, 1]`. Per-model single-model thresholds
and signal settings live under `[worker.confidence.models."<model>"]`. Older stored
transcripts without these fields deserialize with `agreement_score: null`,
`confidence_score: null`, `flagged_for_review: false`, empty `flag_reasons`, and no
contested spans.

When a policy supplies `expected_languages`, supported `Pick` model families (Whisper on
the GPU fork or native Candle, Qwen3-ASR, Cohere 2) emit `language_evidence` with
`allowed_mass` (share of the model's language score inside the list), `fallback_used`, and
`low_score`. Script-only families emit evidence with `allowed_mass: null`; unsupported
models, live streaming paths, and models that ignore the list warn and omit
`language_evidence`. Chunked windows, ROVER consensus, and live windows merge evidence
conservatively (minimum `allowed_mass`, OR of flags). A low score flags the transcript's
utterances for review and is the seam for #133/#134's "something else" routing.
Transcripts produced without an expected-language list omit `language_evidence` entirely
and are unchanged.

## Model provenance

Every final and provisional transcript carries `model_provenance`, a list of `ModelProvenance`
records with `model`, `version`, `purpose` (`asr`, `alignment`, `diarization`, or `embedding`), `status`
(`succeeded`, `failed`, or `skipped`), an optional `error`, and an optional `manifest_id` for
model registry manifests. Multi-model consensus keeps failed model entries alongside the
winning models, and diarization or speaker-matching stages record their models or the reason
they were skipped. Older transcript JSON without the field deserializes with an empty list.

## Rolling corrections

Rolling-corrected live windows are stored as durable `correction` recording events rather
than rewriting transcript rows. Each span refers to a stable utterance ID and, when the
fast transcript has words, stable word IDs plus indices. Provisional transcript rows are
never mutated by corrections, and a correction window is skipped if a final transcript
already exists. Clients apply spans to the provisional transcript in event order; reconnect
replays the durable event stream.


## Two-track echo removal

When a caller explicitly declares which track is the local microphone and which is the clean
remote track, final post-transcription can mark remote voice picked up by the local
microphone as echo. Declared on recording or session creation as:

```json
{
  "track_relationships": [
    {
      "local": { "stream_id": 0, "channel_index": 0 },
      "remote": { "stream_id": 0, "channel_index": 1 }
    }
  ]
}
```

Each pair must reference two distinct tracks, a track may appear in at most one pair, and at
most eight pairs are accepted. sap never guesses track roles: recordings with one track, no
`track_relationships`, or stereo/room tracks left undeclared are unchanged. Responses for
recordings and sessions echo the declared relationships.

After both tracks in a pair have current final transcripts, the worker decodes both tracks
and aligns 20 ms loudness envelopes with a bounded delay. A local utterance is marked only
when **both** evidence checks agree:

- **Audio:** delayed remote audio explains most local energy (default residual ratio
  `<= 0.25`), the local track is clearly quieter (default `<= -10 dB` versus remote), the
  centered log-envelope correlation is at least `0.7`, the delay is within `500 ms`, and at
  least 100 ms of aligned audio exists. Shorter or truncated windows are kept when unsure.
- **Text:** normalized local and remote tokens overlap within `1000 ms` of the aligned
  timestamps with similarity `>= 0.8`.

Silence gating is measured in dBFS against normalized audio (`-60 dBFS` default floor).
Delay search only considers offsets fitting inside the utterance window, so an utterance
timestamped at `t = 0` can only match at zero delay; delayed echo at the very start of a
track is kept when unsure.

This favours keeping words when unsure: headphones with matching words, both people talking
at once, simultaneous short replies such as "yeah", and one person repeating the other's
words stay in the transcript. Clear delayed, attenuated speaker echo is marked. Marked
utterances keep their speaker fields, words, and timings and carry an `echo` object with a
human-readable `reason` plus `delay_ms`, `level_db`, `residual_ratio`, and
`text_similarity`. They are excluded from default transcript responses and recording events,
but remain stored and reviewable:

```
GET /v1/recordings/{id}/transcript?include_echo=true
GET /v1/recordings/{id}/transcript/revisions?include_echo=true
GET /v1/sessions/{id}/transcript?include_echo=true
GET /v1/recordings/{id}?include_echo=true
```

The echo pass runs as a separate `track_echo` job after final transcription. Recording
snapshots, list summaries, and transcript status stay `processing` while that job is queued
or running. Local-track final transcript events and `transcript.ready` webhooks are deferred
only while the remote track's current job is viable (not failed); if remote transcription or
`track_echo` fails terminally, the current stored local transcript is flushed once as a
default filtered `transcript` event plus `transcript.ready`, even without an echo pass
running. Failure flushes lock the session row so they serialize with local completion and
cannot miss a transcript that is still being committed. When echo does apply, event replay and webhook consumers likewise see one post-echo
filtered transcript event instead of a pre-echo full transcript. The stage is not billed as
processed audio, does not change speaker matching, and does not create extra transcript
revisions; the final transcript row is updated in place. Retrying transcription while echo
post-processing runs returns a clear conflict, and a fresh pass is scheduled only after both
current track jobs have final transcripts again. `GET /v1/jobs/{id}` transcript results filter
echo-marked utterances by default. Thresholds are manual defaults configurable with
`SAP_ECHO_*` / `[worker].echo_*` settings (see
[platform configuration](platform-configuration.md)). Live provisional/streaming echo is
deferred; this stage currently applies only to post-transcription recordings.
