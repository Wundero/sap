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
  are remapped into the final text.

A matched speaker's `external_id` and `name` come from the speaker store; request
`speaker_labels` override the display name, and optional in-transcript replacement rewrites
spoken candidate names to that label before post-processing while keeping word timings
consistent.

Provisional live transcript writing replaces the current provisional row and is emitted as a recording event; it is not retained as final revision history. When a session's final job completes, provisional rows are marked superseded and the final becomes the current transcript. Re-running transcription marks older final rows superseded and records a new final revision.

## Agreement metadata

Each utterance serializes three QA fields in API responses:

- `agreement_score`: number in `[0, 1]` where higher means stronger model agreement, or
  `null` when the utterance was produced by only one contributing model and is therefore
  unscored. Two-model consensus uses `1 - WER`; three or more models use the mean per-word
  ROVER vote margin.
- `flagged_for_review`: `true` when the agreement score is below the configured review
  threshold. Unscored utterances are never flagged.
- `contested_spans`: array of `{start_word, end_word, start_ms, end_ms, text, margin}`
  runs from three-model-plus consensus where word margins fell below `0.6`. Two-model and
  unscored utterances return an empty array.

The review threshold defaults to `0.7`, can be set globally with
`SAP_QA_FLAG_THRESHOLD` or `[worker].qa_flag_threshold`, and can be overridden per job or
recording policy with `qa_flag_threshold` in `[0, 1]`. Older stored transcripts without
these fields deserialize with `agreement_score: null`, `flagged_for_review: false`, and
no contested spans.

## Model provenance

Every final and provisional transcript carries `model_provenance`, a list of `ModelProvenance`
records with `model`, `version`, `purpose` (`asr`, `diarization`, or `embedding`), `status`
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
