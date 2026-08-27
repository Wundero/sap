# Phase 08: Speaker Labeling (3 Tiers)

**Goal**: Implement all 4 speaker-label modes per PRD §6: count-only tier (num_speakers hint, no labeling), in-cluster full labeling with pgvector enrollment + self-update loop, external-api tier with Redis caching + Cache-Control honors, and external-postgres tier with dynamic table/column sanitization.

**Dependencies**: Phase 07 (QA scoring, stable segments in job hash), Phase 02 (diarization model service, embedding extractor).

**Estimated time**: 6-8 hours

## Architecture Flow (this phase)

The speaker-label-worker sits between escalate-reconcile-worker and finalize-worker. It is optional: if neither `num_speakers` nor `speaker_source` is set on the request, the worker is a pure passthrough.

```
escalate-reconcile-worker (Phase 05-07):
    → per segment: escalation + reconcile + QA scoring
    → store all segment data in job hash
    → enqueue q:speaker-label

speaker-label-worker (THIS PHASE):
    → consume q:speaker-label
    → read speaker_source + num_speakers from message
    →
    ├── NO num_speakers, NO speaker_source → PASSTHROUGH
    │       clusters remain SPEAKER_00-style, label=null, confidence=null
    │
    ├── num_speakers SET, speaker_source ABSENT → COUNT-ONLY (Tier 1)
    │       num_speakers hint flows back to diarize-worker config
    │       (suppresses over/under-clustering)
    │       output clusters still unlabeled (SPEAKER_00-style)
    │
    └── speaker_source SET → FULL LABELING (Tiers 2/3/4)
        │
        ├── type = "in_cluster" (Tier 2 + Tier 3)
        │       → fetch enrolled speakers + samples from pgvector
        │       → extract centroid embeddings for each diarization cluster
        │       → brute-force cosine similarity across all candidate samples
        │       → match above threshold (default 0.7) → label cluster
        │       → match below threshold → leave unlabeled
        │       → store labeled segments in job hash
        │       → [AFTER finalize] fire-and-forget q:enrollment-update
        │         for high-confidence (≥0.95) matches (self-update loop)
        │
        ├── type = "external_api" (Tier 3)
        │       → per user_id: check Redis cache
        │       → cache MISS → GET {api_base_url}/.../{user_id}
        │       → parse Cache-Control (max-age, no-store, must-revalidate)
        │       → store raw bytes with computed TTL
        │       → compute embeddings from audio bytes at match time
        │       → brute-force cosine similarity → label or unlabeled
        │       → READ-ONLY: no write-back, no enrollment
        │
        └── type = "external_postgres" (Tier 4)
                → SANITIZE table_name, user_id_column, audio_snippet_column
                  against ^[A-Za-z_][A-Za-z0-9_]*$ — REJECT on mismatch
                → build SQL with double-quoted identifiers
                → user_ids values via parameterized bindings ($1), NEVER interpolation
                → ephemeral connection per request (no pooling)
                → fetch bytea audio snippets
                → compute embeddings at match time
                → cosine similarity → label or unlabeled
                → flag error if bytes don't decode as valid audio
    │
    → store labeled segments in job hash
    → enqueue q:finalize

finalize-worker (Phase 08 extension):
    → read speaker labels from job hash
    → include cluster_id, label, confidence in TranscriptResult.segments[].speaker
    → [INVARIANT] speaker.label is null unless speaker_source was set
    → [INVARIANT] speaker.confidence is null unless speaker_source was set
    → for in_cluster matches with confidence ≥ enrollment_confidence_floor:
        fire-and-forget enqueue q:enrollment-update (async, non-blocking)

speaker-label-worker (enrollment-update consumer):
    → consume q:enrollment-update
    → extract embedding from segment audio
    → insert into speaker_samples
    → evict oldest/lowest-confidence sample if > enrollment_sample_cap (default 20)
```

> **Mid-session variant (deferred to Phase 25).** The §6a self-update loop above is the
> *post-session* baseline — it fires only after a job completes, benefiting future sessions.
> The addendum (`prds/live-transcript-addendum-prd.md` §2) specifies a **mid-session** variant
> that fires *during* a long-running live session, for use with Phase 25's progressive-delivery
> mode, so a speaker matched from a thin enrollment sample early in a session gets sharper
> matching for the rest of that same session. That variant reuses this phase's
> `q:enrollment-update` consumer verbatim but is built in Phase 25, not here — it carries a
> distinct, higher risk (an early wrong match that clears the floor can compound within one
> session), and the addendum explicitly says the 0.95 floor is a starting point, not a settled
> answer for the mid-session case specifically.

## Task Dependency Graph

```
T1 (count-only num_speakers hint)
    │
    ├──> T2 (in-cluster pgvector enrollment + matching)
    │       │
    │       └──> T3 (self-updating enrollment loop — depends on T2 tables + matching)
    │
    ├──> T4 (external API tier — independent of T2/T3)
    │
    ├──> T5 (external Postgres tier — independent of T2/T3/T4)
    │
    └──> T6 (tier dispatch router — depends on T1-T5 all existing)
            │
            └──> T7 (E2E tests — depends on T6 wiring all tiers)
```

T1, T2 (partial), T4, T5 are parallelizable.
T3 depends on T2 (needs enrollment tables + matching pipeline).
T6 depends on T1-T5 (routes to all paths).
T7 depends on T6 (all wiring complete).

---

## Detailed Tasks

### Task 1: Count-only tier — num_speakers hint to diarization

- **WHERE**: `services/diarize-worker/src/handler.rs`, `services/speaker-label-worker/src/handler.rs`
- **HOW**:
  - **diarize-worker**: When `num_speakers` is set in the request but `speaker_source` is absent, pass the hint to the diarization clustering config. This suppresses over/under-clustering by informing the clustering algorithm of the expected speaker count. Output clusters remain `SPEAKER_00`-style (no real labels).
  - **speaker-label-worker**: When `num_speakers` is set but `speaker_source` is absent, pass through clusters with `label: null`, `confidence: null`. Store in job hash. Enqueue `q:finalize`. No external calls, no DB queries, no embedding computation — this tier is the cheapest path.
  - Key invariant: count-only must never trigger full labeling logic. The guard lives in the tier dispatch (Task 6).
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p diarize-worker` (num_speakers passed to diarization clustering config); `cargo test -p speaker-label-worker` (count-only path emits null labels); e2e: `num_speakers=3` with no `speaker_source` → 3 unlabeled clusters with `SPEAKER_00`, `SPEAKER_01`, `SPEAKER_02`.

### Task 2: In-cluster tier — pgvector enrollment storage and matching

- **WHERE**: `services/speaker-label-worker/src/in_cluster.rs` (NEW), extend `migrations/003_speaker_embeddings.sql` (or update `002`), `crates/sap-core/src/enrollment.rs` (NEW)
- **HOW**:
  - **Migration**: Ensure `speaker_enrollments` and `speaker_samples` tables exist (from Phase 01). Add compound index on `speaker_samples(speaker_id)` for fast per-speaker lookup. Add IVFFlat vector index on `speaker_samples(embedding)` for ANN-capable retrieval (though matching itself is brute-force across fetched samples).
  - **`crates/sap-core/src/enrollment.rs`**:
    ```rust
    pub struct EnrolledSpeaker {
        pub speaker_id: Uuid,
        pub user_id: String,
        pub display_name: String,
        pub samples: Vec<SpeakerSample>,
    }

    pub struct SpeakerSample {
        pub sample_id: Uuid,
        pub embedding: Vec<f32>,
        pub audio_path: String,
        pub confidence: f64,
    }
    ```
  - **`speaker-label-worker/src/in_cluster.rs`**:
    - `async fn enroll_speaker(pool: &PgPool, user_id: &str, display_name: &str, audio_bytes: &[u8]) -> Result<Uuid>`: Insert speaker row, extract embedding via sherpa-onnx 3D-Speaker model (reuse the same embedding extractor from diarization service, or run locally in speaker-label-worker — model path from config), store in pgvector. Return the new speaker UUID.
    - `async fn get_speaker_candidates(pool: &PgPool, speaker_ids: &[Uuid]) -> Result<Vec<EnrolledSpeaker>>`: Fetch speaker metadata + all stored embedding samples. This is the full candidate pool for matching.
    - `async fn match_clusters(clusters: &[DiarizationTurn], candidates: &[EnrolledSpeaker], embedding_extractor: &EmbeddingExtractor, threshold: f64) -> Result<Vec<LabeledCluster>>`:
      1. For each diarization cluster, compute the centroid embedding: mean of all speaker embeddings assigned to that cluster by the diarization model.
      2. For each cluster: brute-force cosine similarity against ALL candidate samples (all samples from all enrolled speakers).
      3. Best match per cluster: the highest cosine similarity score across all samples of all candidates.
      4. If best match score > `threshold` (default `0.7`), label the cluster with the candidate's `user_id` / `display_name` and record the confidence score.
      5. If best match score ≤ threshold, leave the cluster unlabeled (`label: null, confidence: null`).
    - Embedding extraction reuses the same 3D-Speaker model used by the diarization service. Model path comes from service config. This avoids loading two copies of the same large model.
- **Category**: `ultrabrain` | Skills: [`programming`, `security-review`]
- **Verify**: `cargo test -p speaker-label-worker` — match known speaker embeddings to clusters; e2e: enroll speaker → submit job with `speaker_source.type = "in_cluster"` → speaker correctly labeled in output.

### Task 3: Self-updating enrollment loop (cap + eviction)

- **WHERE**: New consumer in `services/speaker-label-worker/src/in_cluster.rs` for `q:enrollment-update`, `services/finalize-worker/src/enrollment_update.rs` (NEW or extend existing), extend `services/speaker-label-worker/src/in_cluster.rs`
- **HOW** (PRD §6a):
  - **finalize-worker**: After job delivered — meaning BOTH the held-connection response has been sent AND the webhook (if configured) has fired — fire-and-forget enqueue `q:enrollment-update` with message:
    ```json
    {
      "job_id": "uuid",
      "speaker_id": "uuid of matched enrolled speaker",
      "segment_audio_path": "s3 or local path to segment audio",
      "confidence": 0.97
    }
    ```
    One message per high-confidence matched segment. Fire-and-forget means the original job's response latency is unaffected.
  - **speaker-label-worker (enrollment-update consumer)**:
    1. Check `confidence >= enrollment_confidence_floor` (default `0.95`, overridable per-request via `speaker_source.enrollment_confidence_floor`).
    2. If below floor → skip. Do not enroll low-confidence matches.
    3. If above floor: extract embedding from segment audio bytes using the same 3D-Speaker extractor.
    4. Insert new `SpeakerSample` row with the embedding, audio path, and confidence.
    5. Check sample count for this speaker. If count > `enrollment_sample_cap` (default `20`, overridable per-request via `speaker_source.enrollment_sample_cap`):
       - Evict the oldest sample first.
       - If ages are tied, evict the lowest-confidence sample.
    6. This entire flow is **ASYNC and NON-BLOCKING**. It runs independently of the original transcription job and must not affect response time.
  - Conservative defaults: `0.95` confidence floor, `20` sample cap. Config-file overrides for deployment-level policy, per-request overrides for caller control.
- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p speaker-label-worker` — enrollment insert, cap + eviction logic (fill to 20, add 21st, verify oldest evicted), below-floor skip; e2e: run job with in-cluster labeling → verify `q:enrollment-update` message enqueued → consume it → verify sample count grows (up to cap).

### Task 4: External API tier — Redis-cached snippet retrieval with Cache-Control

- **WHERE**: `services/speaker-label-worker/src/external_api.rs` (NEW), extend `crates/sap-redis/` for cache TTL support
- **HOW** (PRD §6b):
  - `async fn fetch_user_snippets(api_base_url: &str, user_ids: &[String], redis: &RedisClient, config: &Config) -> Result<Vec<UserAudioSnippet>>`:
    1. For each `user_id` in the list: check Redis cache key `rag:external_api:{user_id}`.
    2. **Cache HIT**: return cached raw audio bytes directly (skip HTTP call).
    3. **Cache MISS**: issue `GET {api_base_url}/api/user-audio-snippets/{user_id}`. Expect response body to be raw audio bytes with `Content-Type: audio/*`.
    4. Parse `Cache-Control` response header:
       - `no-store` → do NOT cache. Use the bytes once and discard.
       - `max-age=N` → cache for N seconds from time of fetch.
       - `must-revalidate` → respect. Before serving a cached entry past its max-age, re-check with the server (conditional GET or re-fetch). If re-fetch fails, serve stale at caller's risk (log warning).
       - No `Cache-Control` header → use default TTL from config: `rag.external_api.default_cache_ttl_seconds` (default `7200` = 2 hours).
       - Multiple directives in one header → honor the most restrictive combination that makes sense.
    5. Store raw audio bytes in Redis with the computed TTL.
    6. Compute embedding from the (possibly cached) audio bytes at match time using the same 3D-Speaker extractor. Do NOT assume the response is already a vector.
  - **Read-only mode**. No write-back. No self-updating enrollment for external API tier. This is a one-way fetch-and-match.
  - HTTP client tuning: use `reqwest` with reasonable timeouts (connect: 5s, total: 30s), TLS via rustls. Validate that response body is actually audio bytes (check Content-Type header, not just magic bytes — if Content-Type is `application/json` or `text/html`, treat as an error, don't try to decode as audio).
- **Category**: `unspecified-high` | Skills: [`programming`, `security-review`]
- **Verify**: `cargo test -p speaker-label-worker` — cache hit returns without HTTP call, cache miss fetches and stores, TTL computed correctly from max-age, no-store skips caching, no header falls back to default 7200s; e2e: job with `speaker_source.type = "external_api"` → speakers labeled from API-fetched snippets; mock server simulating various Cache-Control scenarios via wiremock.

### Task 5: External Postgres tier — dynamic table/column + identifier sanitization

- **WHERE**: `services/speaker-label-worker/src/external_postgres.rs` (NEW)
- **HOW** (PRD §6c — **CRITICAL: security-sensitive**):
  - `async fn fetch_snippets_from_external_pg(postgres_url: &str, table_name: &str, user_id_column: &str, audio_snippet_column: &str, user_ids: &[String]) -> Result<Vec<UserAudioSnippet>>`:
    1. **IDENTIFIER SANITIZATION** (MUST DO FIRST, before any SQL is built):
       - Validate ALL three identifiers (`table_name`, `user_id_column`, `audio_snippet_column`) against the strict allowlist regex: `^[A-Za-z_][A-Za-z0-9_]*$`.
       - If ANY identifier does not match: **REJECT immediately**. Return a clear error — do not attempt to escape, quote, or transform invalid identifiers. The error message must name which identifier failed and show the invalid value.
       - This regex permits: standard SQL identifiers like `users`, `user_id`, `audio_snippet`, `MyTable`, `column_1`, `_private`. It rejects: `table; DROP TABLE users--`, `"quoted"`, `table name` (contains space), `1table` (starts with digit), empty string, identifiers with special characters.
    2. Once validated, build the SQL query using proper double-quoted identifier quoting:
       ```sql
       SELECT "{user_id_column}", "{audio_snippet_column}"
       FROM "{table_name}"
       WHERE "{user_id_column}" = ANY($1)
       ```
       Identifiers are the ONLY dynamic part of the SQL structure. The curly-brace interpolation here is for the validated identifiers only, which have been proven safe.
    3. User IDs (the actual VALUES) go through parameterized query bindings (`$1` = `&user_ids`), NEVER string interpolation. This is the standard defense against SQL injection in the data values.
    4. **Ephemeral connection per request**: create a new `sqlx::PgConnection` (NOT a pool), use it for this single query, close it. Do not pool connections. Do not persist credentials beyond the job lifetime. The `postgres_url` lives only in the job message and is dropped after the fetch.
    5. Assume `audio_snippet_column` is `bytea` of raw audio bytes (mirroring the external API's raw-bytes contract).
    6. Compute embeddings from the fetched bytes at match time.
    7. If fetched bytes don't decode as valid audio → flag an error per-failure. Do not silently skip. The error should surface in the job result so the caller knows which user's snippet failed to decode.
  - Security invariants that tests must verify:
    - No SQL injection via identifiers (rejected by regex, not escaped).
    - No SQL injection via user_id values (parameterized bindings).
    - No connection pooling — each fetch opens and closes its own connection.
    - No credential persistence — postgres_url dropped after fetch.
- **Category**: `ultrabrain` | Skills: [`programming`, `security-review`]
- **Verify**: `cargo test -p speaker-label-worker`:
  - Valid identifiers: `users`, `user_id`, `audio_snippet`, `MyTable`, `column_1`, `_private` all pass sanitization.
  - INVALID identifiers MUST be rejected: `table; DROP TABLE users--`, `"quoted"`, `table name`, `1table`, `` (empty), `col@bad`.
  - SQL injection attempts against user_id values: `"1; DROP TABLE users--"` → caught by parameterized binding, no SQL executed.
  - Valid identifiers → query succeeds, audio bytes returned, embeddings computed.
  - Invalid audio bytes → error flagged per-user, not silently swallowed.
  - e2e: job with `speaker_source.type = "external_postgres"` and valid identifiers → speakers labeled from external DB.

### Task 6: Speaker-label-worker handler — tier dispatch router

- **WHERE**: `services/speaker-label-worker/src/handler.rs`
- **HOW**:
  - Consume `q:speaker-label` messages.
  - Read `speaker_source` and `num_speakers` fields from the job request.
  - Dispatch table:

    | `speaker_source` | `num_speakers` | Path | Behavior |
    |---|---|---|---|
    | `None` | `None` / not set | Passthrough | Clusters remain `SPEAKER_00`-style, `label: null`, `confidence: null`. Enqueue `q:finalize`. |
    | `None` | Set (int > 0) | Count-only (Task 1) | Pass `num_speakers` to diarization hint. Clusters still unlabeled. Enqueue `q:finalize`. |
    | `Some({ type: "in_cluster", ids: [...] })` | Optional | In-cluster (Tasks 2 + 3) | Fetch enrolled speakers from pgvector by IDs. Match clusters. Store labels. Enqueue `q:finalize`. After finalize delivers, fire-and-forget `q:enrollment-update` for high-confidence matches. |
    | `Some({ type: "external_api", user_ids: [...], api_base_url: "..." })` | Optional | External API (Task 4) | Fetch audio snippets per user_id via HTTP. Cache in Redis per Cache-Control. Compute embeddings. Match clusters. Enqueue `q:finalize`. |
    | `Some({ type: "external_postgres", user_ids: [...], postgres_url: "...", table_name: "...", user_id_column: "...", audio_snippet_column: "..." })` | Optional | External Postgres (Task 5) | Sanitize identifiers. Fetch bytea snippets via ephemeral connection. Compute embeddings. Match clusters. Enqueue `q:finalize`. |

  - **Matching convergence**: all three full-labeling paths (in_cluster, external_api, external_postgres) converge on the same matching step:
    1. Compute centroid embedding for each diarization cluster (mean of all speaker embeddings in that cluster).
    2. Brute-force cosine similarity against all candidate embeddings.
    3. Best match per cluster wins if score > configurable similarity threshold (default `0.7`).
    4. Below threshold → cluster remains unlabeled.
  - After matching: store labeled segments in job hash, enqueue `q:finalize`.
  - **Config**: similarity threshold default `0.7`, overridable via service config file. Keep config surface small: one threshold governs all three tiers since the matching algorithm is identical.
- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p speaker-label-worker` — all 5 dispatch paths (passthrough, count-only, in_cluster, external_api, external_postgres) correctly routed; wrong source type yields clear error; missing required fields per source type yields validation error; e2e with each tier exercised.

### Task 7: E2E speaker labeling tests

- **WHERE**: `tests/e2e/speakers.rs` (NEW)
- **HOW** — 9 scenarios covering all tiers and edge cases:

  1. **Count-only**: Submit job with `num_speakers = 3`, no `speaker_source`. Expect 3 diarization clusters, all with `SPEAKER_00`-style cluster IDs, all with `label: null`, `confidence: null`.

  2. **In-cluster matching**: Enroll 2 speakers with distinct audio samples. Submit job with `speaker_source.type = "in_cluster"` and their speaker IDs. Expect both speakers correctly labeled in output segments, each with `label` matching the enrolled display name and `confidence` above threshold.

  3. **In-cluster self-update**: Run job with in_cluster labeling. Verify that after finalize completes, a `q:enrollment-update` message was enqueued for each high-confidence match. Consume the enrollment-update messages. Verify sample count for each matched speaker increased by 1.

  4. **External API**: Submit job with `speaker_source.type = "external_api"`, valid `api_base_url` pointing to a test mock that returns raw audio bytes. Expect speakers labeled correctly from the mocked API responses.

  5. **External Postgres (valid)**: Submit job with `speaker_source.type = "external_postgres"` and valid Postgres identifiers (`users`, `user_id`, `audio_snippet`). Expect speakers labeled from the test database.

  6. **External Postgres (invalid identifier)**: Submit job with an invalid identifier like `table; DROP TABLE users--`. Expect the request to be rejected with a clear error (400-level), or the job to fail with an error that names the invalid identifier.

  7. **Passthrough (no speaker config)**: Submit job without any `speaker_source` and without `num_speakers`. Expect all clusters to be `SPEAKER_00`-style with `label: null`, `confidence: null`. Verify this is a true no-op: no DB queries, no HTTP calls, no embedding computation.

  8. **Enrollment confidence floor**: Enroll a speaker. Run a job with in_cluster labeling where the match confidence is below `enrollment_confidence_floor` (default `0.95`). Verify the speaker is labeled (matching threshold `0.7` was met) but no `q:enrollment-update` message is enqueued (below enrollment floor).

  9. **Enrollment sample cap + eviction**: Pre-fill `speaker_samples` for a speaker to the `enrollment_sample_cap` (default `20`). Run a job that produces a new high-confidence match. Verify the new sample is inserted and the oldest sample is evicted, keeping total count at exactly `20`.

- **Category**: `deep` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test --test speakers` passes all 9 scenarios.

---

## Acceptance Criteria

- [ ] **Count-only**: `num_speakers` hint flows to diarization clustering config; output clusters unlabeled.
- [ ] **In-cluster enrollment**: endpoint stores speaker embeddings in pgvector; `get_speaker_candidates` fetches all samples.
- [ ] **In-cluster matching**: centroid cosine similarity correctly labels clusters above threshold (default 0.7); leaves clusters unlabeled below threshold.
- [ ] **Self-update loop**: high-confidence (≥0.95) matches trigger async `q:enrollment-update`; sample count grows up to cap (20); eviction removes oldest/lowest-confidence sample past cap.
- [ ] **Self-update non-blocking**: enrollment update does not affect original job response latency — fire-and-forget from finalize-worker.
- [ ] **External API**: audio snippets fetched per user_id, cached in Redis with Cache-Control TTL honored (max-age, no-store, must-revalidate, no header → default 7200s fallback).
- [ ] **External API read-only**: no write-back, no enrollment, no pgvector interaction.
- [ ] **External Postgres**: dynamic table/column identifiers sanitized against `^[A-Za-z_][A-Za-z0-9_]*$`; invalid identifiers rejected with clear error.
- [ ] **External Postgres SQL safety**: identifiers double-quoted after validation; user_id values via parameterized `$1` bindings; ephemeral connections per request; no credential pooling.
- [ ] **External Postgres error handling**: undecodable audio bytes flagged per-user, not silently skipped.
- [ ] **Tier dispatch**: all 5 paths (passthrough, count-only, in_cluster, external_api, external_postgres) correctly routed in speaker-label-worker handler.
- [ ] **Matching convergence**: all three full-labeling tiers use identical centroid + cosine similarity + threshold logic.
- [ ] **No regression**: passthrough mode (no `speaker_source`, no `num_speakers`) still works — no external calls, no DB queries, no embedding computation.
- [ ] **E2E test suite**: all 9 scenarios pass (`cargo test --test speakers`).

## Commit Strategy

Branch: `phase-08-speakers`

Atomic commits (order matters — each builds on the prior):

1. `feat(diarize): pass num_speakers hint to diarization clustering` — diarize-worker reads `num_speakers` from request, passes to clustering config.
2. `feat(speaker-label): add count-only tier passthrough` — speaker-label-worker detects count-only mode, passes through unlabeled clusters.
3. `feat(speaker-label): add in-cluster pgvector enrollment and matching` — `enrollment.rs` types, migration for speaker tables + indices, `in_cluster.rs` with enroll/get/match functions, centroid + cosine similarity matching.
4. `feat(speaker-label): add self-updating enrollment loop with cap and eviction` — `q:enrollment-update` consumer, confidence floor gate, sample cap with oldest/lowest-confidence eviction, fire-and-forget from finalize-worker.
5. `feat(speaker-label): add external API tier with Redis caching and Cache-Control` — `external_api.rs` with HTTP fetch, Redis caching, Cache-Control header parsing (max-age, no-store, must-revalidate, default fallback), embedding extraction at match time.
6. `feat(speaker-label): add external Postgres tier with identifier sanitization` — `external_postgres.rs` with regex-based identifier validation (reject, don't escape), double-quoted identifier SQL, parameterized user_id bindings, ephemeral connections.
7. `feat(speaker-label): add tier dispatch router in handler` — 5-path dispatch table in handler.rs, validation of required fields per source type, convergence on shared matching step.
8. `test(e2e): add speaker labeling test suite covering all 3 tiers` — 9 scenarios in `tests/e2e/speakers.rs`.
