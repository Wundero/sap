# Async multilingual transcription pipeline — build spec for Claude Code

You are implementing a self-hosted, async (non-realtime) audio transcription pipeline. This
document is both the PRD and your working brief — treat every "Requirement" as something to
build, every "Assumption" as something to flag back to me if it turns out wrong rather than
silently guessing around, and every "Open question" as something to ask about before making an
irreversible architectural choice.

The system must be deployable as a set of Docker containers composed via a **Docker Swarm
stack file for the MVP**. Don't build in AWS-specific primitives anywhere (no SQS, no ECS
task-definition-only features) — every stateful/coordination piece (queueing, caching, blob
storage) must be something the cluster runs itself.

## 1. Goals

- Transcribe async audio (files, not live streams) with reasonably good accuracy on
  low-quality recordings (speakerphone captures, room recordings, multiple mic distances).
- Support code-switching (multiple languages within one audio track, including within a
  single speaker turn).
- Support speaker diarization without hallucinating speaker count; accept an optional
  expected-speaker-count hint per request.
- Support speaker labeling against enrolled voice snippets, as one of three independent,
  optional tiers (see §6).
- Automatic language detection, no manual language selection required.
- Utterance/word-level timestamps.
- Broad language support — Mandarin, Hindi, Korean, English, French are priority languages,
  but the model choice should cover as many languages as reasonably possible.
- Optional per-request keyterm/domain-vocabulary list to bias transcription accuracy, plus a
  short descriptive prompt, a find/replace mechanism, and premade domain "modes" — see §12.
- Config-driven dual/triple-ASR cross-referencing for accuracy, with cost as an accepted
  tradeoff (see §5).
- Pluggable speaker-candidate storage for labeling (in-cluster, external API, or external
  Postgres) — see §6. Extended with caller-supplied speaker labels, in-transcript name
  replacement, a min/max speaker-count range, and multi-channel diarization — see §13.
- Optional filler-word filtration on final transcript text — see §14.
- Graceful crash handling: a worker crash mid-job should only require retrying the stage that
  crashed, not the whole job (see §4).

## 2. Non-goals

- No translation of spoken text.
- No live/realtime transcription — batch/async only.
- No on-device or IoT deployment target.
- No LLM-based post-processing or "speech understanding" of the transcript content
  (summarization, Q&A, etc.). Any reconciliation logic must be deterministic/algorithmic
  (e.g. ROVER-style alignment + voting), not LLM-based.
- No cross-language merging of hypotheses — reconciliation only ever operates between
  hypotheses transcribed in the same detected language.
- **Scaling/autoscaling is explicitly out of scope for the MVP.** Don't build replica-count
  logic, load-based scaling, or scale-to-zero behavior. Whoever deploys this stack decides
  replica counts and scaling policy themselves at the Swarm level (`docker service scale`,
  etc.) — your job is to make each service statelessly horizontally-replicable, not to build
  any scaling mechanism.

## 3. Deployment & data residency constraints

- **Must run fully self-hosted with no runtime calls to external APIs or model hubs.** All
  model weights must be baked into images at build time (or pulled from an internal/private
  artifact store you control) — never downloaded from Hugging Face/ModelScope/etc. at
  container start. Assume the build environment has internet access; assume the runtime
  environment does not.
- All processing and storage must be capable of running within a single customer-controlled
  environment (VPC/cluster) with no third-party network dependency, for data-residency and
  HIPAA-adjacent compliance reasons.
- Prefer Rust for every orchestration/worker/alignment service. Python is acceptable and
  expected only for the vLLM-served ASR model itself (§4.3) — keep it isolated behind a
  clean internal API so it's swappable.
- Use the `earshot` Rust crate for VAD in `preprocess-worker` specifically (prior experience
  with it), rather than a different VAD implementation.
- Postgres (with `pgvector`) is available and preferred for storing speaker enrollment
  embeddings and job metadata that needs to outlive Redis.
- Job queueing/coordination runs on **Redis** (Streams, for consumer-group redelivery — see
  §4.4), deployed as a stack service. Redis also backs the external-API RAG response cache
  (§6b).
- Audio bytes and intermediate segment audio are stored on a **shared block/file volume**
  mounted at the same path on every node running a stage-worker service, rather than passed
  through Redis messages or an object-store API. Queue messages carry file paths (job id +
  stage + filename) on that shared volume, never raw audio payloads. This was chosen over an
  S3-compatible object store (MinIO was the original proposal, ruled out due to its 2025
  licensing change) specifically because it avoids per-request object-store overhead and the
  volume abstraction is portable across deploy targets. The actual shared-volume mechanism
  (NFS-backed Docker volume, a distributed filesystem, etc.) is a deploy-time choice — the
  stack file should reference a named volume and assume it resolves to *something* shared
  across nodes, not hardcode a specific backend.

## 4. Architecture overview

The pipeline is a chain of small, independently-deployable stage services, each consuming
from its own Redis Stream and publishing to the next. This is deliberate, not incidental
complexity: it means a crash in, say, the reconciliation stage only requires retrying
reconciliation, not re-running diarization or the primary ASR pass.

```
gateway -> q:preprocess -> preprocess-worker
                              |-> q:diarize -> diarize-worker --\
                              \-> q:transcribe-primary -> transcribe-worker --| (fan-in)
                                                                               v
                                                          q:align-merge -> align-merge-worker
                                                                               v
                                                q:escalate-reconcile -> escalate-reconcile-worker
                                                                               v
                                                      q:speaker-label -> speaker-label-worker
                                                                               v
                                                            q:finalize -> finalize-worker
                                                                               v
                                        held connection response (gateway) + webhook POST
```

### 4.1 Stage services and their queues

| Stage service | Consumes | Calls | Produces / enqueues |
|---|---|---|---|
| `preprocess-worker` | `q:preprocess` | VAD via the `earshot` Rust crate + denoise (`sherpa-onnx` enhancement model or equivalent) | writes preprocessed audio to the shared volume; enqueues **both** `q:diarize` and `q:transcribe-primary` (parallel fan-out) |
| `diarize-worker` | `q:diarize` | `diarization` model service | writes diarization result to job state; if `transcribe-primary` result already present for this job, enqueues `q:align-merge` (fan-in — see below), else marks itself done and returns |
| `transcribe-worker` | `q:transcribe-primary` | `asr-primary` model service | writes primary transcript + per-word confidence to job state; same fan-in check as above, mirrored |
| `align-merge-worker` | `q:align-merge` | (pure logic) | merges diarization turns with primary-transcript words into per-segment records; enqueues `q:escalate-reconcile` |
| `escalate-reconcile-worker` | `q:escalate-reconcile` | `asr-secondary` / `asr-tertiary` model services, only for segments the gate escalates | runs the escalation gate, reconciliation (confidence-select or ROVER), and QA agreement scoring per §5; enqueues `q:speaker-label` |
| `speaker-label-worker` | `q:speaker-label` | Postgres/pgvector, external API, or external Postgres per §6 — only if the request asked for it | resolves speaker labels (or passes through untouched if the request opted out); enqueues `q:finalize` |
| `finalize-worker` | `q:finalize` | (pure logic) | assembles final transcript, persists it, publishes job completion (for `gateway`'s held connection), POSTs the webhook if configured, and fire-and-forget enqueues `q:enrollment-update` for the in-cluster self-update loop (§6a) if applicable |

**Fan-in mechanics:** `diarize-worker` and `transcribe-worker` run in parallel off the same
preprocessed audio. Use an atomic check in the job's Redis hash (e.g. `HSETNX` a
`diarize_done`/`transcribe_done` flag) so that whichever of the two finishes *second* is the
one that enqueues `q:align-merge` — never both, never neither.

### 4.2 Model-serving services (called by the stage workers above, not stage services themselves)

1. **`asr-primary`** — Qwen3-ASR (1.7B, with 0.6B as a lighter config option) served via
   vLLM's official serving path. Apache 2.0 licensed. Exposes transcription with automatic
   language ID, context biasing/keyterm support, and per-token/word confidence (get this via
   logprobs from the API if not returned directly — the escalation gate needs it). Pair with
   `Qwen3-ForcedAligner-0.6B` for word-level timestamps if needed.
2. **`asr-secondary`** — Rust service wrapping `sherpa-onnx` running an ONNX export of
   Whisper large-v3 (or turbo). Default escalation target. Accepts an audio *segment*, not a
   full file, plus a language hint.
3. **`asr-tertiary`** (only invoked when `escalation_width=2`) — same `sherpa-onnx` pattern,
   running Parakeet-TDT (CC-BY-4.0).
4. **`diarization`** — Rust service using `sherpa-onnx`'s offline speaker diarization
   (pyannote segmentation + embedding extractor + clustering). Accepts an optional
   `num_speakers` hint, passed straight through to clustering rather than auto-estimated.

Don't fold these into their calling stage-worker containers — they're GPU/model-serving
processes with a different scaling profile than the CPU-bound orchestration logic that calls
them.

### 4.3 Infrastructure services

- **`redis`** — off-the-shelf image. Backs Streams-based queueing, job state, job-completion
  pub/sub, and the external-API RAG cache.
- **shared volume** — not a service/container of its own, but a named Docker volume mounted
  identically across every stage-worker service in the stack file, backing uploaded audio and
  intermediate segment audio referenced by queue messages (see §3).
- **`postgres`** (with `pgvector`) — in-cluster speaker enrollment storage (§6a) and any job
  metadata that needs to outlive Redis.

### 4.4 Crash handling

Use Redis Streams (not plain lists) with consumer groups for every `q:*` queue, specifically
because Streams give you the pending-entries-list mechanism: a message is only removed from
the pending list once its consumer explicitly acknowledges it. If a worker crashes mid-message,
the message stays claimable and another replica of the *same* stage picks it up — no other
stage's work is repeated. Only acknowledge a message after both (a) the stage's own work
succeeded and (b) the next stage's enqueue succeeded, so a crash between those two never
silently drops a job.

### 4.5 Request lifecycle: held connection + webhook, both

`gateway` is the only service called directly by upstream systems. On `POST /v1/transcriptions`
(§7):

1. Write the audio to the shared volume, create a job id, write the initial job record to
   Redis, enqueue `q:preprocess` — and hold the accepting HTTP connection open (no
   202-and-disconnect), subject to `max_http_wait_seconds` (§4.6).
2. `gateway` blocks on the job's Redis pub/sub completion channel (or a blocking read on a
   per-job result key) until `finalize-worker` publishes completion.
3. When the job completes, two things happen, independently of each other:
   - the still-open original HTTP connection receives the full result as its response body.
   - if the request included a `webhook_url`, `finalize-worker` also POSTs the same result
     payload there.
4. Both delivery paths are best-effort independent — a webhook failure must not affect the
   held-connection response, and a caller disconnecting early must not stop the webhook from
   firing once the job finishes.

Document realistic HTTP client/proxy timeouts for this — holding a connection open for a
multi-minute job is intentional here, not a bug.

### 4.6 `max_http_wait_seconds`

Deployment-level config (mounted config file, not per-request), default `0` = wait
indefinitely. If set to a positive value and the job hasn't finished by then:

- `gateway` responds on the held connection with a distinct in-progress response (e.g.
  `202 Accepted` with the job id) rather than continuing to hold it open — the job itself
  keeps running to completion regardless of this timeout.
- If a `webhook_url` was provided, final delivery still happens there once the job finishes,
  same as always.
- If no `webhook_url` was provided and the wait limit was hit, the caller needs some way to
  retrieve the eventual result — add `GET /v1/transcriptions/{job_id}` returning the same
  response body as §7 once `finalize-worker` completes (and a simple in-progress status
  before then). This endpoint is worth having regardless of `max_http_wait_seconds`, but it
  becomes load-bearing once that config is set to a nonzero value.

## 5. Escalation, reconciliation, and QA — implementation detail

Owned by `escalate-reconcile-worker`. This is the core accuracy-vs-cost logic; get the state
machine right before optimizing anything else.

**Unit of work:** every decision below operates per diarized/VAD segment, not per file.

**Escalation gate:** for each segment, compute a trigger signal from (a) the primary model's
own average token confidence for that segment and (b) a cheap signal-quality estimate from
preprocessing (e.g. SNR estimate). If either is below its threshold, escalate the segment.
Default thresholds should be **conservative** (bias toward escalating rather than trusting a
borderline-confident primary hypothesis) — start with escalating anything below roughly the
25th percentile of the primary model's own confidence distribution on clean speech, and
tune from real traffic; expose it as `escalation_threshold`, overridable per request.

**Reconciliation:**
- `escalation_width=1` (only `asr-secondary` runs): compare average confidence between the
  two hypotheses for the segment and take the higher-confidence one. No alignment needed.
- `escalation_width=2` (`asr-secondary` + `asr-tertiary` both run): ROVER-style multiple
  sequence alignment across all three hypotheses, per-word vote. Implement the
  alignment/voting algorithm natively (edit-distance based MSA + per-word
  majority/confidence-weighted vote) — never call out to an LLM for this. NIST's SCTK ROVER
  implementation is a reasonable reference to check your implementation against.

**QA flagging:** every escalated segment gets an agreement score:
- 2-way: whole-segment word-error-rate between the two hypotheses.
- 3-way: per-word vote margin from the ROVER alignment (a free byproduct — don't recompute a
  separate metric). Surface contested spans, not just a whole-segment flag.
- Segments below `qa_flag_threshold` (independently configurable from `escalation_threshold`,
  also conservative-by-default and overridable per request) get `flagged_for_review: true`,
  with all hypotheses retained so a reviewer can see what each model produced.
- Non-escalated segments have no agreement score and are never flagged.

**Language handling:** feed the primary model's detected language back as a hint to any
escalated secondary/tertiary calls for that segment. Do not build a full per-language model
router — see Assumptions.

## 6. Speaker labeling — optional, tiered, pluggable storage

Speaker features are **three independent, opt-in tiers** — a request can pick any one of
them, and picking a richer tier doesn't require the others:

| Tier | Request fields | Behavior |
|---|---|---|
| **None** | neither `num_speakers` nor `speaker_source` set | Diarization auto-estimates speaker count; output clusters are `SPEAKER_00`-style with no labels. |
| **Speaker count only** | `num_speakers` set, `speaker_source` omitted | Diarization uses the count hint to suppress over/under-clustering; output clusters are still unlabeled. |
| **Full labeling** | `speaker_source` set (`num_speakers` may also be set) | Diarization clusters get matched against a candidate embedding set per §6a-c. |

`speaker-label-worker` should check which tier applies and do nothing beyond the tier
requested — full labeling logic must never run when `speaker_source` is absent.

The core idea across all three modes is the same: pull a small set of reference **audio
snippets** by user id (typically under 10 users per request), build an ephemeral in-memory
embedding set from them using the same extractor used everywhere else in the pipeline, and
do brute-force cosine similarity against the diarized cluster centroids. This is deliberately
not an ANN/vector-index problem at this scale — don't build vector-index infrastructure for
it.

**a) In-cluster** — request supplies a list of speaker ids. `speaker-label-worker` pulls
stored embeddings from Postgres/`pgvector` directly (these were computed once at enrollment
time, not re-derived per request — the one mode where the "small RAG db" is precomputed
rather than assembled fresh). This is the only mode with write-back:
- Enrollment (adding a speaker + reference snippets) is a separate endpoint/flow writing into
  the same table. Alongside embeddings, enrollment also stores a **list of candidate names**
  per speaker (e.g. `["Dr. Smith", "Alex Smith"]`) — this feeds the in-transcript name
  replacement behavior in §13.2, and is why this storage mode (uniquely among the three) can
  support that feature without the caller having to supply names on every request.
- **Self-updating enrollment**, conservative by default: after a job's results have been
  delivered (both delivery paths, never blocking either), for segments matched to an
  in-cluster speaker with high confidence, `q:enrollment-update` asynchronously extracts that
  segment's audio and adds its embedding as an additional reference sample. Conservative
  defaults, both overridable per request: confidence floor **0.95** cosine similarity before
  a segment is eligible to feed back, and a cap of **20** stored reference samples per
  speaker (oldest/lowest-confidence sample evicted first past the cap). This must never
  affect the response latency of the job that triggered it.

**b) External API** — request supplies a list of user ids plus a base API URL.
`speaker-label-worker` calls `GET {api_base_url}/api/user-audio-snippets/{user_id}` per id
(confirm/adjust the exact path against whatever's actually running, but that's the intended
shape), expecting a response whose body is **raw audio bytes** with a `Content-Type` header
giving the MIME type. Cache the raw response per user id in Redis, **respecting real
`Cache-Control` semantics** from that response (`max-age`, `no-store`, `must-revalidate`,
etc.). When the response has **no `Cache-Control` header at all**, fall back to a default TTL
of **2 hours** — a config-file value (not per-request; it's a deployment-level policy), e.g.
`rag.external_api.default_cache_ttl_seconds`. Compute the embedding from the (possibly
cached) audio bytes at match time — don't assume the response is already a vector. Read-only:
no write-back, no self-updating enrollment.

**c) External Postgres** — request supplies a Postgres connection URL, plus the same list of
user ids. The expected contract is any table with a `(user id, audio snippet)`-shaped tuple —
`speaker-label-worker` computes the embedding itself from each fetched snippet, same as (b).
Table and column names are **configurable per request** (e.g. `table_name`, `user_id_column`,
`audio_snippet_column`) to work against arbitrary existing schemas — this requires real
identifier sanitization since these values get interpolated into SQL:
- Validate every identifier against a strict allowlist pattern (e.g.
  `^[A-Za-z_][A-Za-z0-9_]*$`) and reject anything that doesn't match — don't attempt to
  escape/quote arbitrary input instead of rejecting it.
- Once validated, use proper identifier quoting (double-quoted identifiers) when building the
  query — identifiers are the only dynamic part of the SQL structure; all *values* (the user
  id list) must still go through parameterized query bindings, never string interpolation.
- Treat the connection as ephemeral/per-request — don't pool or persist credentials beyond
  the job's lifetime.
- Assume the audio snippet column is a `bytea` of raw audio bytes (mirroring (b)'s raw-bytes
  contract) unless told otherwise — flag back if a fetched value doesn't look like decodable
  audio rather than silently failing the whole request.

All three modes converge on the same in-memory matching step: compute each diarized
cluster's centroid embedding, cosine-similarity match against whatever candidate embeddings
were retrieved or computed, attach the best match + score if it clears a configurable
similarity threshold, else leave the cluster unlabeled.

## 7. API contract

Single primary endpoint on `gateway` (framework choice up to you — Axum is a reasonable
default):

```
POST /v1/transcriptions
  multipart: audio file
  json fields:
    num_speakers: { min: int | null, max: int | null } | null   # see §13.1 for semantics;
                                                                   # replaces the old plain-int
                                                                   # form
    prompt: string | null             # short descriptive sentence -- see §12.1
    keyterms: (string | { keys: string[] })[] | null   # see §12.2
    find_replace: { key: string, value: string, replace: bool }[] | null   # see §12.3
    mode: string | null               # premade dictionary name, e.g. "pharmaceutical",
                                       # "legal" -- see §12.4
    escalation_width: 0 | 1 | 2       # 0 = primary only, 1 = confidence-select, 2 = ROVER
    escalation_threshold: float | null    # override conservative default, this request only
    qa_flag_threshold: float | null       # override conservative default, this request only
    webhook_url: string | null            # optional; see §4.5 for delivery semantics
    filter_filler_words: bool         # default false -- see §14
    speaker_source: {                     # optional; omit entirely for the "none" or
                                           # "count only" tiers -- see §6
      "type": "in_cluster" | "external_api" | "external_postgres",
      "ids": string[] | null,                       # in_cluster: speaker ids to pull
      "api_base_url": string | null,                 # external_api
      "user_ids": string[] | null,                   # external_api and external_postgres
      "postgres_url": string | null,                 # external_postgres
      "table_name": string | null,                   # external_postgres, sanitized (§6c)
      "user_id_column": string | null,               # external_postgres, sanitized
      "audio_snippet_column": string | null,         # external_postgres, sanitized
      "enrollment_confidence_floor": float | null,   # in_cluster only, override conservative default
      "enrollment_sample_cap": int | null            # in_cluster only, override conservative default
    } | null
    speaker_labels: { [speaker_id: string]: string } | null   # see §13.2
    replace_labels_in_transcript: bool   # default true -- see §13.2
    channel_speakers: [ { speakers: string[], ... } ] | null   # multi-channel only,
                                                                  # per-channel speaker_source
                                                                  # equivalents -- see §13.3

Response 200 (delivered on the held connection, and to webhook_url if provided -- see §4.5):
  {
    "segments": [
      {
        "channel": int | null,   # null for single-channel audio; see §13.3
        "start": float, "end": float,
        "speaker": { "cluster_id": string, "label": string | null, "confidence": float | null },
        "language": string,
        "text": string,
        "confidence": float,
        "escalated": bool,
        "agreement_score": float | null,
        "flagged_for_review": bool,
        "hypotheses": [ { "model": string, "text": string, "confidence": float } ] | null,
        "keyterms": [ { "key": string, "value": string, "start_index": int, "end_index": int,
                         "confidence": float, "replaced": bool } ]   # see §12.5
      }
    ]
  }
```

`speaker.label` is only ever populated when `speaker_source` was set on the request; it's
`null` for the "none" and "count only" tiers even though `speaker.cluster_id` is always
present.

## 8. Docker / deployment requirements

- One `Dockerfile` per service: stage workers (`preprocess-worker`, `diarize-worker`,
  `transcribe-worker`, `align-merge-worker`, `escalate-reconcile-worker`,
  `speaker-label-worker`, `finalize-worker`, `gateway`), model-serving services
  (`asr-primary`, `asr-secondary`, `asr-tertiary`, `diarization`), and infra (`redis` and
  `postgres` can use off-the-shelf images with a thin init/migration wrapper for Postgres).
  The shared volume (§3) isn't a service — declare it as a named volume in the stack file and
  mount it identically into every stage-worker service.
- GPU-requiring services (`asr-primary`, and `asr-secondary`/`asr-tertiary` if
  GPU-accelerated ONNX execution is used) should declare their GPU requirement via Swarm's
  node-level `generic_resources` mechanism rather than a hardcoded `--gpus` flag.
- Provide both a `docker-compose.yml` (local dev/testing) and a Swarm-ready
  `docker-stack.yml` bringing up every service above on a shared network. Keep the two
  structurally in sync -- the stack file is the MVP deploy target, compose is for local
  iteration.
- Model weights: a documented, repeatable build-time process that copies from a local
  artifact directory populated ahead of time from an internet-connected machine -- never
  `RUN wget`/`huggingface-cli download` at build *or* run time from a public model hub, to
  satisfy §3's airgapped requirement.
- No health check should depend on external network access.
- The service config file mentioned in §6b (`rag.external_api.default_cache_ttl_seconds`,
  default `7200`) should live in a mounted config file (not baked into the image), so it can
  be changed at deploy time without a rebuild. Same pattern applies to the conservative
  defaults in §5 and §6a if that turns out to be a cleaner mechanism than per-request-only
  overrides -- your call, just be consistent about where "default" values live.

## 9. Suggested build order

1. Stand up the two model-serving services first, in isolation, with their own thin HTTP
   wrappers: `asr-primary` (Qwen3-ASR via vLLM) and `diarization` (sherpa-onnx). Verify each
   independently before any queueing exists.
2. Stand up `redis` and the shared volume, then build the stage-worker skeleton end to end as a
   passthrough: `gateway` -> `preprocess-worker` -> fan-out to `diarize-worker` +
   `transcribe-worker` -> fan-in -> `align-merge-worker` -> `escalate-reconcile-worker` (as a
   no-op passthrough, `escalation_width=0` only) -> `speaker-label-worker` (no-op passthrough)
   -> `finalize-worker` -> held-connection response. Get this whole chain working, including
   the webhook delivery path, before adding any accuracy features.
3. Kill a worker mid-job deliberately and confirm only that stage retries, not the whole
   pipeline -- validate the crash-handling premise (§4.4) before building on top of it.
4. Add `asr-secondary` and real escalation-gate + confidence-select reconciliation into
   `escalate-reconcile-worker` (`escalation_width=1`).
5. Add `asr-tertiary` and full ROVER reconciliation (`escalation_width=2`).
6. Add QA agreement scoring/flagging on top of whichever reconciliation path ran.
7. Build out `speaker-label-worker`'s three tiers in order: count-only (cheapest, no new
   infra), then in-cluster full labeling (Postgres/pgvector, enrollment, self-update loop),
   then external-api, then external-postgres (with sanitized dynamic table/column support).
8. Containerize everything per §8, write the airgapped build process, produce
   `docker-compose.yml` and `docker-stack.yml`.
9. Add the keyterms/prompt/find-replace pipeline (§12) as a post-processing pass in
   `finalize-worker` (or a new stage if it grows complex enough to warrant its own queue),
   including the premade-mode merge semantics — build the merge logic against a couple of
   trivial placeholder modes before real pharmaceutical/legal term lists exist.
10. Extend `speaker-label-worker` for §13: min/max count range, `speaker_labels` override,
    in-transcript name replacement (reusing §12's detect/replace machinery), and multi-channel
    per-channel configuration.
11. Add `filter_filler_words` (§14) as the last post-processing step in the chain.

## 10. Assumptions (flag back if wrong, don't silently override)

- Per-file/per-call metadata about expected participant count or language is *not* reliably
  available upstream -- hints are optional, best-effort inputs, not guaranteed ground truth.
- A full per-language model router was considered and explicitly rejected in favor of a
  single multilingual primary (Qwen3-ASR) with language hints.
- Reconciliation must remain deterministic/algorithmic (ROVER-style), not LLM-based.
- It's acceptable for escalated segments to cost noticeably more compute/time than
  non-escalated ones.
- Speaker candidate sets are small in practice (under 10 typically) -- brute-force in-memory
  matching is the right design point, not ANN indexing.
- The shared volume backing audio/segment data (§3) resolves to *something* mounted
  identically across every node running a stage-worker service -- the specific backend (NFS,
  a distributed filesystem, etc.) is a deploy-time choice outside this spec's scope, but the
  stack file's named-volume reference should assume that precondition is met.
- Replica counts, autoscaling, and warm-vs-cold-start behavior are the deployer's problem,
  not something to build logic for.
- External-API and external-Postgres RAG snippet responses are raw, decodable audio bytes --
  if a fetched value doesn't decode as audio, treat it as an error to surface, not something
  to silently skip.
- Premade mode content (the actual pharmaceutical/legal/etc. term lists) is a content
  authoring task, tracked separately from this build — the merge *mechanism* in §12.4 is in
  scope, populating real dictionaries is not.
- In-transcript name replacement (§13.2) matches on the stored candidate names as literal or
  near-literal text spans, using the same matching approach as keyterm/find-replace detection
  (§12) — not a separate NER/entity-recognition system.

## 11. Open questions for me (ask before deciding)

- How fuzzy should name matching be for §13.2's in-transcript replacement — exact string
  match only, or some tolerance for how a name might actually get transcribed (nicknames,
  misheard syllables)? Too strict misses real mentions; too fuzzy risks replacing an unrelated
  word that happens to resemble a stored name.
- Whether `filter_filler_words` (§14) needs a language-specific word list per supported
  language, or whether a single cross-lingual heuristic is acceptable for the MVP — filler
  words don't translate directly (e.g. English "um" vs. equivalent disfluencies in Mandarin
  or Hindi), so this likely needs per-language lists rather than one global list, but that's
  a real content/scope decision, not just an implementation detail.

## 12. Keyterms, prompting, and find/replace

Three distinct mechanisms, each solving a different accuracy problem — don't collapse them
into one field:

### 12.1 Prompt

A short, descriptive sentence about what the audio represents (e.g. "A clinical intake
conversation between a therapist and patient"), fed to `asr-primary` as context to bias which
words it's inclined to pick in ambiguous cases. This is not a keyterm list and not a
transcript instruction — it's the same kind of thing as a short scene-setting caption. Keep
it small; this is priming, not a knowledge base.

### 12.2 Keyterms

A list of words/phrases with **correct spelling** for terms the ASR is prone to mishear or
misspell — acronyms, proper nouns, domain jargon. Each entry is either a plain string (the
correct spelling) or an object `{ "keys": string[] }` when multiple plausible spellings of
the *same* term could reasonably appear (e.g. `{ "keys": ["CBT", "see BT"] }`) — all variants
in a `keys` group bias toward the same correct output. This feeds `asr-primary`'s existing
context-biasing mechanism (§4.2) — no new model capability required, just a richer input
format than the old plain `string[]`.

### 12.3 Find/replace

A list of `{ key, value, replace }` triples, independent of keyterms (a term can be in one,
both, or neither list):

- `key` — the term to detect in the transcript (e.g. `"CBT"`).
- `value` — its expansion/canonical form (e.g. `"Cognitive Behavioral Therapy"`).
- `replace` — if `true`, the transcript text itself is rewritten to use `value` in place of
  the detected `key`; if `false`, the original text is left as-is and the match is only
  surfaced as metadata (§12.5).
- Same `{ "keys": [...] }` alternate-spelling grouping as §12.2 is supported here too, for
  the same reason — multiple plausible transcribed spellings of one term.

Detection should run as a post-processing pass over the reconciled transcript text (not
inside `asr-primary`'s decode step), since it needs to operate on final text regardless of
which reconciliation path produced it.

### 12.4 Premade modes

A `mode` string (e.g. `"pharmaceutical"`, `"legal"`) selects a **premade bundle** of a
prompt, a keyterm list, and find/replace pairs — a standard dictionary for a domain
(pharmaceutical: generic + brand drug names, dosage-behavior terms; legal: case names, Latin
phrases, common disambiguation pairs). These are maintained as static config bundles, not
user-editable data — building out the actual pharmaceutical/legal term lists is a content
task, not an architecture task, and is explicitly not scoped in detail here.

**Merge semantics when a request supplies both a `mode` and its own `prompt`/`keyterms`/
`find_replace`** — this is the part to get exactly right, since the three fields merge
differently:

- **Prompt**: the user-supplied `prompt`, if present, **fully replaces** the mode's prompt.
  Not concatenated, not appended — one prompt wins.
- **Keyterms**: **merged**, with **exact-match-only deduplication** — if the same string (or
  the same `keys` group, compared element-wise) appears in both the mode's list and the
  user's list, keep one copy; anything not an exact match is kept as a separate entry even if
  it's semantically similar.
- **Find/replace**: merged as a map keyed by `key` — **user-supplied keys completely
  override** the mode's entry for that same key (the user's `value`/`replace` win outright,
  not merged field-by-field), while keys present only in the mode's bundle pass through
  unchanged.

### 12.5 Output annotation

Every detected keyterm or find/replace match is surfaced per-segment as a `keyterms` array
(§7's response schema) — `{ key, value, start_index, end_index, confidence, replaced }` —
regardless of whether `replace` was `true` or `false`. This lets a caller always see what was
detected even when the text itself wasn't rewritten, and lets a reviewer verify a replacement
was correct even when it was.

## 13. Diarization enhancements

### 13.1 Speaker count as a min/max range

`num_speakers` (§7) is now `{ min: int | null, max: int | null }`, replacing the old plain
integer. `null` on either bound behaves as its natural extreme: `min: null` behaves as `0`,
`max: null` behaves as unbounded (auto-detect the upper bound, same as today's fully-auto
behavior when no hint is given at all). Both bounds are optional independently — a caller can
supply just a `min`, just a `max`, both, or neither (equivalent to the old "none" tier).
Clustering (§4.2's `diarization` service) needs to accept both bounds rather than a single
target count, constraining rather than fixing the result.

### 13.2 Speaker labels and in-transcript name replacement

Two related but separate additions to the `in_cluster` speaker-source tier (§6a) specifically
— these depend on that tier's candidate-name storage (§6a), so they're not available under
`external_api`/`external_postgres`, which have no name data to work from:

- **`speaker_labels`**: `{ [speaker_id]: label }` — overrides what string is used for that
  speaker in the output (`speaker.label` in §7's response schema) instead of whatever name
  resolution would otherwise produce. E.g. `{ "userid_1": "Clinician", "userid_2": "Patient"
  }` — the caller controls the vocabulary that shows up in the transcript, independent of
  whatever names are actually stored for that speaker.
- **`replace_labels_in_transcript`**: default **`true`** (opt-out, not opt-in) — when a
  speaker's stored candidate names (§6a) are detected *spoken* within the transcript text
  itself (e.g. someone says "Thanks, Dr. Smith" and "Dr. Smith" is a stored candidate name
  for that speaker), replace that in-text mention with the speaker's resolved label. This
  reuses the same detect-and-replace machinery built for find/replace (§12.3) — a speaker's
  candidate names are effectively an auto-generated, per-request find/replace list, matched
  against the resolved `speaker_labels` value the same way a `key`/`value` pair would be.
  Set `replace_labels_in_transcript: false` to leave spoken names untouched even though
  speaker labeling and `speaker.label` resolution still happen normally.

### 13.3 Multi-channel diarization

When the input audio has multiple channels, each channel is diarized **independently** —
don't merge channels into one diarization pass. Each output segment (§7's response schema)
gets a `channel` field (`null` for single-channel audio, an integer index otherwise).

`channel_speakers` (§7) lets a caller supply per-channel speaker configuration, mirroring
`speaker_source`/`num_speakers`/`speaker_labels` but scoped to one channel each:

```
channel_speakers: [
  { speakers: ["userid_1"], ... },                    # channel 0
  { speakers: ["userid_2", "userid_3"], ... }          # channel 1
]
```

This is what makes it possible for one channel to correctly resolve to multiple distinct
speakers (e.g. two people on a shared line) while another channel resolves to just one,
within a single request. When `channel_speakers` is present, it takes precedence over the
top-level `speaker_source`/`num_speakers`/`speaker_labels` fields *for the channels it
covers*; a channel not covered by any entry falls back to the top-level configuration if
present, or the "none" tier otherwise.

Multi-**stream** input (multiple simultaneous audio streams, each potentially multi-channel,
diarized jointly into one resulting transcript) is a related but separate capability, scoped
to `live-transcription-prd.md` rather than here, since it's fundamentally about how audio is
*ingested* (multiple concurrent WebSocket streams composing one session) rather than how a
single already-assembled file is diarized. This document's job is accepting and correctly
diarizing whatever channel layout the resulting file has, regardless of how many streams
contributed to producing it.

## 14. Output quality

`filter_filler_words` (§7), default **`false`** — when `true`, a post-processing pass over
the final reconciled transcript text removes filler words/disfluencies (e.g. "um", "uh",
"like" as a filler rather than a comparison). This runs after reconciliation and after
keyterm/find-replace processing (§12), on whichever text those steps produced, so filtering
never interferes with keyterm detection matching against the original wording.