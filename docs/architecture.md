# Architecture

SAP is a multi-stage audio transcription pipeline coordinated entirely through Redis
Streams. Each stage is a standalone worker process consuming one stream and producing onto
the next, so the pipeline is horizontally scalable and crash-resilient without a central
orchestrator.

## Pipeline overview

```
                         ┌─────────────┐
   audio ──►  gateway ──► │ preprocess  │──┐
              (HTTP)      └─────────────┘  │
                                           ├──► q:diarize ────────────┐
                                           │                          ├─► q:align-merge (fan-in gate)
                                           └──► q:transcribe-primary ─┘
                                                                         │
   result ◄── finalize ◄── q:finalize ◄── speaker-label ◄── q:speaker-label ◄── escalate-reconcile
                ▲                                                             ▲
                └──────────── (enrollment side-loop: q:enrollment-update) ────┘
```

Seven stages, in order: `preprocess → diarize → transcribe-primary → align-merge →
escalate-reconcile → speaker-label → finalize`. The first stage fans **out** to two
parallel workers; a **fan-in gate** waits for both before the merge stage runs.

| Stage | Stream | Consumer group | What it does |
|---|---|---|---|
| gateway | — | — | Accepts upload, writes audio to shared volume, enqueues `q:preprocess` |
| preprocess | `q:preprocess` | `preprocess` | Decodes/validates audio, splits into segments, fans out |
| diarize | `q:diarize` | `diarize` | Speaker segmentation + embeddings |
| transcribe | `q:transcribe-primary` | `transcribe` | ASR on each segment |
| align-merge | `q:align-merge` | `align-merge` | Merges diarization + transcription into aligned segments |
| escalate-reconcile | `q:escalate-reconcile` | `escalate-reconcile` | Re-transcribes low-confidence segments, merges hypotheses |
| speaker-label | `q:speaker-label` | `speaker-label` | Labels speaker clusters (or passthrough) |
| finalize | `q:finalize` | `finalize` | Assembles result, delivers held connection + webhook |
| (side) enrollment | `q:enrollment-update` | `enrollment-update` | Self-updating speaker enrollment loop |
| (side) dead-letter | `q:dead-letter` | `dlq-monitor` | Failed jobs after N delivery attempts |

## Data flow

1. `gateway` receives a `multipart` POST (`audio` file + `request` JSON), generates a
   `JobId` (UUIDv4), writes the audio to `{shared_volume}/{job_id}/original.wav`, seeds the
   `job:{job_id}` Redis hash, and enqueues a `PreprocessMessage` on `q:preprocess`.
2. Each worker reads a message, processes it, updates the `job:{job_id}` hash, and enqueues
   the next stage's message. Audio/segment artifacts are passed by **path on the shared
   volume**, never through Redis.
3. `finalize` assembles the final `TranscriptResult`, publishes completion on Redis pub/sub
   (so a held gateway connection can return), and fires the webhook if `webhook_url` is set.

## Redis Streams design

- **Consumer groups** give at-least-once delivery with per-consumer PEL
  (pending entries list). Each worker runs its own group with a stable consumer name.
- **`XAUTOCLAIM` reaper**: a background loop in each worker reclaims PEL entries idle
  longer than `min_idle` (60s) — this is how a killed worker's in-flight message gets
  redelivered to a surviving replica, without re-running earlier stages.
- **Idempotency / exactly-once fan-in**: `FanInGate.check_and_enqueue` uses `HSETNX
  {stage}_done` on the job hash. The align-merge gate waits for both `diarize_done` and
  `transcribe_done`; only the *last* worker to finish sees `HSETNX` return 1 and enqueues
  `q:align-merge`. Redelivered messages are no-ops (the done flag already exists).
- **Delivery accounting**: each redelivery increments `job:{id}` field `delivery_count`.
  After `max_delivery_count` (default 3), the reaper `XACK`s the message and `XADD`s it to
  `q:dead-letter`, and marks the job `failed`.
- **`data` field convention**: every stream entry is `XADD <stream> MAXLEN ~ 10000 * data
  <json>` — the single `data` field holds the serde-JSON of the message struct.

## Escalation & reconciliation

`align-merge` produces aligned segments with per-segment confidence. The
`escalate-reconcile` worker compares each segment's agreement score against
`escalation_threshold` (default `0.05`):

- **`escalation_width=0`** — primary transcript only, no escalation.
- **`escalation_width=1`** — confidence-select: low-agreement segments are re-transcribed by
  the secondary model; the higher-confidence hypothesis wins.
- **`escalation_width=2`** — ROVER: primary + secondary + tertiary hypotheses are
  word-aligned and merged by vote, producing a reconciled text plus per-hypothesis entries.

QA scoring runs on top of whichever reconciliation path executed: each segment gets an
`agreement_score`; segments below `qa_flag_threshold` (default `0.70`) are
`flagged_for_review: true` with all hypotheses retained.

Thresholds are per-request overrides (`escalation_threshold`, `qa_flag_threshold`) or
service config defaults. Reconciliation is deterministic/algorithmic (ROVER-style), never
LLM-based.

## Speaker labeling

Five routing paths, selected by the `speaker_source` field of the request:

| Path | Trigger | Behavior |
|---|---|---|
| passthrough | `speaker_source` absent, no `num_speakers` | Clusters stay `SPEAKER_00`-style, unlabeled |
| count-only | `speaker_source` absent, `num_speakers` set | Same, but `label`/`confidence` cleared |
| in-cluster | `type: "in_cluster"` | Match clusters against pgvector-enrolled speakers |
| external API | `type: "external_api"` | Fetch raw snippets over HTTP, embed, match |
| external Postgres | `type: "external_postgres"` | Fetch `bytea` snippets from an external DB |

All three full-labeling tiers share one path: compute per-cluster centroid embeddings from
segment audio, then **in-memory brute-force cosine** matching against candidate embeddings
(threshold `similarity_threshold`, default `0.7`).

- **pgvector schema**: `speaker_enrollments` (speaker_id, user_id, display_name) and
  `speaker_samples` (speaker_id FK, `embedding vector(192)`, audio_path, confidence). An
  `ivfflat vector_cosine_ops` index exists, but matching is currently done in Rust — the
  index is storage-only until an ANN operator query is added.
- **Enrollment self-update**: matched segments with `confidence >= enrollment_confidence_floor`
  (default `0.95`) are re-enrolled via `q:enrollment-update`, then `enforce_sample_cap`
  evicts the oldest/lowest-confidence samples above the cap (default 20).
- **Identifier sanitization**: external-Postgres table/column names are allowlisted against
  `^[A-Za-z_][A-Za-z0-9_]*$`; user-id values are SQL-bound (`ANY($1)`), never interpolated.

## Gateway delivery

Two delivery paths for the final result:

- **Held connection**: if `max_http_wait_seconds > 0`, the gateway subscribes to a Redis
  pub/sub channel and holds the HTTP connection until the result is published (or the
  timeout elapses), then returns the full `TranscriptResult` with `200`. Timeout → `202`
  with `{job_id, status: "pending"}`.
- **Webhook**: `finalize` POSTs the result to `webhook_url` (best-effort; see
  [docs/api.md](api.md) for the payload).

## Component map

| Service | Type | Ports | Notes |
|---|---|---|---|
| gateway | HTTP (axum) | 3000 | Entry point; held connection + webhook |
| preprocess-worker | Redis consumer | 9101 (health) | Audio decode, segmentation, fan-out |
| diarize-worker | Redis consumer | 9102 | Calls `diarization` model service |
| transcribe-worker | Redis consumer | 9103 | Calls `asr-primary` |
| align-merge-worker | Redis consumer | 9104 | Fan-in + segment alignment |
| escalate-reconcile-worker | Redis consumer | 9105 | Calls `asr-secondary`/`asr-tertiary` |
| speaker-label-worker | Redis consumer | 9106 | Labels; enrollment side-loop |
| finalize-worker | Redis consumer | 9107 | Result assembly, pub/sub, webhook |
| dlq-worker | Redis consumer | 8090 | Drains dead-letter queue |
| asr-primary | model service | 8000 | Qwen3-ASR via vLLM (GPU) |
| asr-secondary | model service | 8001→8080 | Whisper large v3 (sherpa-onnx) |
| asr-tertiary | model service | 8002→8080 | Parakeet-TDT (sherpa-onnx) |
| diarization | model service | 8003→8080 | pyannote + 3D-Speaker |
| admin | Next.js | 3001→3000 | Dashboard (reads Postgres) |

See [docs/live-architecture.md](live-architecture.md) for the streaming (live) system.
