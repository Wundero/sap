# DISCOVERIES — SAP Monorepo

Implementation notes, API quirks, deviations from plans, and lessons from each phase.

---

## Phase 01 — Monorepo Infrastructure

### W0: Root Config Alignment

**redis features**: Workspace `redis = { features = ["tokio-comp", "streams"] }` was insufficient. Needed `aio` and `connection-manager` added for `redis::aio::ConnectionManager` and pubsub.

**Cargo.toml `[build]` key**: The `[build] rustc-wrapper` key is valid only in `.cargo/config.toml`, not in `Cargo.toml`. Produces `unused manifest key: build` warning. Should be moved.

**Migration gaps** (fixed):
- `speaker_samples.speaker_id` FK missing `ON DELETE CASCADE`
- `speaker_enrollments.user_id` index was plain INDEX, should be UNIQUE
- Missing `ivfflat` index on `speaker_samples.embedding`
- Schema not wrapped in `BEGIN/COMMIT` transaction

### T2: sap-core

**`result_large_err` clippy nursery lint**: `figment::Error` is 208 bytes (>128 bytes threshold). `SapConfig::load()` returns `Result<Self, Box<figment::Error>>` instead of `Result<Self, figment::Error>`. Deviation from plan spec; required by clippy `nursery = "warn"` in workspace lints.

**`#[from]` on Redis/Serde errors removed**: Plan spec used `#[from] redis::RedisError` and `#[from] serde_json::Error`, but those require the crates as direct dependencies. sap-core should not depend on `redis`. Switched to plain String-based variants. Callers do manual `.map_err()`.

**`tracing` usage**: Added `#[tracing::instrument]` on `SapConfig::load()` to satisfy `unused_crate_dependencies` lint. Otherwise the dep would be flagged as unused.

## Phase 04 — Crash Handling Validation

### T1: XAUTOCLAIM Reaper (sap-redis)

**`claim_pending` type bug existed since inception**: XAUTOCLAIM returns `[cursor: String, entries: Array]` from Redis, but `query_async::<StreamClaimReply>` tried to deserialize the entire outer array. The first element (cursor string `"0-0"`) caused `"Response type not hashmap compatible"` panic. Never caught because all worker mains handle `claim_pending` errors with `warn!` and continue. Fix: parse as raw `redis::Value`, extract `parts[1]` (entries array), deserialize as `StreamClaimReply`.

**XAUTOCLAIM JUSTID not used**: Plan specified JUSTID flag for ID-only returns, but the test expectations require full message data (to extract job_id from `data` field for delivery_count lookup). Using standard XAUTOCLAIM without JUSTID preserves data access.

**ReaperConfig API**: Added to `StreamConsumer` as `reclaim_stale()` method taking `&ReaperConfig` + `&mut ConnectionManager` (state_conn for hash ops). Reaper logic: XAUTOCLAIM → extract job_id from data → HGET delivery_count → if ≥ max: XACK + XADD to dead-letter + set status=failed → else: HINCRBY delivery_count. Background loop via `start_reaper()` spawns tokio task with periodic sleep.

**`extract_job_id` helper**: Generic JSON extraction via `serde_json::Value` — works for both `TestMsg { job_id, text }` and `sap_queue::messages` types (which serialize `JobId` as UUID string).

### T2: Idempotent Stage Handlers (7 workers)

**Done-flag inconsistency**: FanInGate uses HSETNX with value `"1"`, but preprocess-worker used HSET with `"true"`. Standardized all to HSETNX `"1"` matching `JobState::hsetnx_done()`.

**Missing done flags**: align-merge, escalate-reconcile, speaker-label, finalize workers had NO `{stage}_done` flags before this phase. Each now sets flag via `JobState::hsetnx_done()` or `cmd("HSETNX")` after successful work.

**FanInGate pre-set conflict**: Diarize/transcribe workers initially placed `hsetnx` BEFORE FanInGate, which caused FanInGate's own HSETNX to return 0 (field already exists) → `set == 1` check failed → fan-in never triggered. Fix: place `hsetnx` AFTER the FanInGate call (harmless no-op since FanInGate already set it, but serves as guard for redelivery check at handler top).

**finalize-worker idempotency**: Uses HSETNX as atomic check-and-set at handler entry. If not-first (field already existed): skip result assembly + webhook firing, but STILL publish pub/sub via CompletionBridge (gateway may be waiting on fresh held connection). This is the only handler that must re-publish pub/sub on redelivery.

**`redis::AsyncCommands` import** mostly unused: Several worker tasks added `use redis::AsyncCommands` for `conn.hget()` but some transitioned to `cmd("HGET")` pattern for consistency. `hset_nx` vs `hsetnx` method name caught by compiler — AsyncCommands trait uses `hset_nx` (snake_case).

### T3: DLQ Worker

**Postgres integration deferred**: `handle_dead_letter()` updates Redis job hash (status=failed, error_message, failed_stage, delivery_count). Postgres `jobs` table UPDATE is noted as TODO — requires `sqlx` dependency which is not yet in workspace.

**`next_dead_letter` and `extract_job_id` marked `#[allow(dead_code)]`**: Included per plan spec for future streaming consumption, but main.rs implements its own loop. Unused code annotated to avoid warnings.

### Test Isolation

**Cross-test stream contamination**: Adding new idempotency tests to workers revealed pre-existing isolation issues. Shared Redis streams (`q:finalize`, `q:align-merge`, `q:diarize`) accumulated messages from different test binaries running in parallel (cargo test default is `--test-threads=N`). Fix: run Redis-dependent tests with `--test-threads=1`. See AGENTS.md reference: `cargo test -p sap-redis -- --test-threads=1`.

**speaker-label-worker Q_FINALIZE cleanup**: Idempotency test originally cleaned up shared `Q_FINALIZE` stream, racing with integration test. Removed stream cleanup — only job-specific keys cleaned.

### Docker Compose

**No worker Dockerfiles existed**: Created 9 multi-stage Dockerfiles (cargo-chef pattern from asr-secondary) for: preprocess, diarize, transcribe, align-merge, escalate-reconcile, speaker-label, finalize, dlq-worker, gateway. All use `debian:bookworm-slim` runtime, `redis:6379` as default REDIS_URL, `restart: unless-stopped`.

**Missing gateway Dockerfile**: Gateway service had no Dockerfile. Created with `/health` endpoint healthcheck on port 3000.

### T3: sap-queue

**Parallel build race**: sap-queue depends on `sap_core::types::JobId`. Wave 1 ran T2 and T3 in parallel — T3 couldn't compile its tests until T2 finished. Code written against JobId spec contract, verified at Wave 1 gate. No semantic issues — JobId is a simple Uuid newtype.

### T4: sap-redis

**redis 0.25 API notes**:
- Uses `redis::AsyncCommands` trait (NOT `StreamCommands` from older docs)
- `query_async::<_, T>(&mut conn)` — needs explicit type annotation for T
- `XACK` expects `&[id]` (slice), not a single `&str`
- `on_message()` returns `impl Stream<Item = Msg>` — needs `StreamExt::next()` from `futures-util`
- Added `futures-util = "0.3"` to dependencies

**JobId parsing**: JobId has no `FromStr` impl. Fan-in gate parses via `uuid::Uuid::parse_str().map(JobId::from)`.

**Test isolation**: Redis tests use unique stream keys per test. `--test-threads=1` required to avoid inter-test key collisions. Clean up with `DEL` after each test.

### T5: sap-audio

**No `earshot` usage**: VAD is energy-based (RMS per 20ms frame) rather than using the `earshot` crate. Plan listed earshot in workspace deps but Task 5 spec uses energy-based VAD.

**WAV quantization**: f32 → i16 → f32 round-trip has ~0.00003 max error per sample. Test tolerance set at 0.01.

### T6: sap-model

**reqwest multipart feature**: Workspace `reqwest` features were `["json", "stream"]` — missing `multipart`. Added `features = ["multipart"]` in sap-model's Cargo.toml to enable `reqwest::multipart::Form` and `reqwest::multipart::Part`.

**No sap-core dep**: Model clients use their own result types (`PrimaryTranscriptResult`, `SecondaryTranscriptResult`, `DiarizationTurn`) — no dependency on sap-core needed.

### T7: sap-testutil

**Dependency trimming**: Removed `uuid` and `tokio` from deps. `uuid` is not directly referenced (JobId comes through `sap_core`). `tokio` is not needed (FakeRedisClient uses `std::sync::Mutex`).

**`publish = false`**: Crate is internal-only, not published to crates.io.

### T12: sap-live-core

**No deviations from plan**. Chunk frame parser uses big-endian u32, flag bits for audio_chunk/end_of_stream. Reorder/dedup works correctly.

### T13: sap-auth

**No direct `uuid` dep**: Plan says "uuid is NOT a direct dependency — use through sap_live_core::types::SessionId". Parsed SessionId strings via `serde_json::from_str::<SessionId>(&format!("\"{s}\""))` — works because SessionId derives Deserialize through uuid's serde support.

**axum 0.7 `async_trait` requirement**: `FromRequestParts` in axum 0.7 uses `#[async_trait]`. Implementing extractors requires `async-trait` in Cargo.toml and `#[async_trait]` on the impl block. Without it, lifetime parameter mismatch errors occur.

**Dependency trimming**: Task spec Cargo.toml listed `thiserror`, `tokio`, `tower`, `rand`, `chrono` — none used in token or middleware code. Removed to keep manifest honest.

**Timing-safe comparison**: Hex-encoded signatures compared with XOR-accumulate (`diff |= a ^ b`), checked at end (`diff != 0`). Not using `constant_time_eq` crate — standard pattern sufficient for HMAC.

**Token redaction**: Manual `Debug` impls for `AccessToken` and `RefreshToken` output `<redacted>` to prevent token leakage in logs.

### General

**Edition 2024**: All crates use Rust edition 2024. No issues encountered.

**Workspace lints**: `missing_docs = "warn"` and `unused_crate_dependencies = "warn"` apply to all crates. Required doc comments on public items and careful dependency management.

**Parallel agent contention**: 5 `cargo test` invocations in Wave 1 shared `target/` and serialized on Cargo's build lock. Code authoring parallelized; builds queued. ~55% speedup vs sequential.

**Service stubs**: All 16 service crates have `main.rs` that prints service name + "stub — not yet implemented". They compile but have zero tests and zero business logic.

---

## Phase 02 — Model-Serving Services

### T2: asr-secondary

**Sherpa-onnx native libraries required for linking**: Same situation as T4 diarization. `sherpa-onnx-sys` v0.1.13 only emits link directives; the build environment must provide `libsherpa-onnx-c-api.so` and `libonnxruntime.so` and set `SHERPA_ONNX_LIB_DIR`.

**`OfflineRecognizer` is not `Send`/`Sync`**: The high-level Rust wrapper holds a raw C pointer, so it cannot be moved into an `Arc<dyn AsrEngine>` shared across Axum's multi-threaded runtime without `unsafe impl`. The workspace denies `unsafe_code`, so `SherpaAsrEngine` spawns a dedicated worker thread that owns the recognizer and exposes it via a `tokio::sync::mpsc` channel. This satisfies the `Send + Sync` requirement on the `AsrEngine` trait while keeping the recognizer on a single thread.

**tower `util` feature needed for tests**: `tower::ServiceExt::oneshot` is gated behind the `util` feature. Added `features = ["util"]` to the crate's `tower` dependency so handler unit tests can drive the Axum router directly.

**Response types derive `Deserialize`**: `TranscribeResponse` and `TokenInfo` derive `Serialize` for the HTTP response and `Deserialize` so unit tests can deserialize the JSON body back into typed values for assertions.

### T4: diarization

**Sherpa-onnx native libraries required for linking**: The `sherpa-onnx-sys` v0.1.13 build script only emits `cargo:rustc-link-lib=dylib=sherpa-onnx-c-api` and `onnxruntime`. It does not build from source or auto-download. Local builds and the Dockerfile must provide pre-built shared libraries and set `SHERPA_ONNX_LIB_DIR` to the `lib` directory containing `libsherpa-onnx-c-api.so` and `libonnxruntime.so`. The Dockerfile downloads `sherpa-onnx-v1.13.4-linux-x64-shared-lib.tar.bz2` and copies the libraries into the runtime image so the rpath recorded at link time resolves.

**FastClusteringConfig.num_clusters is `i32`, not `Option<i32>`**: The task spec mentioned `Option<i32>`, but the crate uses `i32` with `-1` as the auto-cluster sentinel. The service converts `X-Num-Speakers` to `i32`, defaulting to `-1` when the header is absent.

**OfflineSpeakerDiarization is recreated per request**: The C++ object is not thread-safe for concurrent reuse. `SherpaDiarizer` holds a base `OfflineSpeakerDiarizationConfig`, clones it per call, adjusts `num_clusters`, creates a new `OfflineSpeakerDiarization`, processes the samples, and drops it.

**WAV decode returns sample rate but handler does not validate it**: `decode_wav` returns `(samples, sample_rate)`. The handler ignores the rate because the diarizer expects the segmentation model's sample rate and will error internally if mismatched. Keeping the rate in the signature leaves room for future validation.

**Integration test needs a library target**: Because `tests/smoke.rs` imports `diarization::handler`, the crate needed `src/lib.rs` re-exporting `handler`. The binary remains in `src/main.rs`.

---

## Phase 02+ (TBD)

### asr-live-fast-en

**Sherpa-onnx `OnlineRecognizer` is not `Send`/`Sync`**: The Rust wrapper holds raw pointers, so it does not implement `Send` or `Sync`. `SherpaLiveEngine` and `SherpaLiveStream` use `unsafe impl Send` (and `Sync` for the engine) because the underlying C object is thread-safe for the operations used and all access is serialized through a mutex. The workspace `unsafe_code = "deny"` lint is overridden at the implementation site with `#[allow(unsafe_code)]` because FFI boundary safety cannot be expressed without it.

**Transducer config for Zipformer streaming**: `OnlineRecognizerConfig.model_config.transducer` must be populated with `encoder`, `decoder`, and `joiner` ONNX paths. `decoding_method` is set to `"greedy_search"` and `enable_endpoint` is `true` for turn-boundary detection. `OfflineRecognizer` and `Paraformer` config are not used.

**ChunkFrame wire protocol**: Each WebSocket binary message may contain one or more `ChunkFrame`s. Audio payload is little-endian 16-bit mono PCM and is converted to normalized `f32` samples before being fed to the recognizer. `FLAG_END_OF_STREAM` triggers final decoding and a WebSocket close.

**Native libraries still required**: Same as diarization — `sherpa-onnx-sys` links dynamically against `libsherpa-onnx-c-api.so` and `libonnxruntime.so`. The Dockerfile downloads `sherpa-onnx-v1.13.4-linux-x64-shared-lib.tar.bz2` and copies the libraries into the runtime image.

---

_Add more discoveries here as subsequent phases are implemented._

## Phase 02 — asr-tertiary Parakeet-TDT service

- `sherpa-onnx-sys` links native shared libraries (`libsherpa-onnx-c-api.so`, `libonnxruntime.so`) at build time. The build script only uses `SHERPA_ONNX_LIB_DIR` when set; otherwise linking fails. For local development we downloaded `sherpa-onnx-v1.13.4-linux-x64-shared-lib.tar.bz2` from the k2-fsa releases and pointed `SHERPA_ONNX_LIB_DIR` at its `lib/` directory.
- `OfflineRecognizer` from `sherpa-onnx` is `!Send`/`!Sync` because it wraps a raw C pointer. The handler pattern keeps the recognizer on a dedicated worker thread and exposes an async channel to Axum's multi-threaded runtime, avoiding any `unsafe impl Send/Sync`.
- Axum 0.7 depends on `tower` 0.5. The workspace declares `tower = "0.4"`, so `asr-tertiary` overrides to `tower = { version = "0.5", features = ["util"] }` so that `tower::util::ServiceExt::oneshot` works with `Router` in tests.
- `Cargo.toml` was trimmed: removed unused `sap-core` and `tokio-test`, added `reqwest` for the ignored smoke integration test.
- The Dockerfile downloads the same shared sherpa-onnx archive in the builder stage and copies the `.so` files into the runtime image so the image is self-contained.

---

## Dependency Version Notes

| Dep | Version | Notes |
|-----|---------|-------|
| redis | 0.25 | `AsyncCommands` trait, `query_async::<_, T>` pattern |
| axum | 0.7 | `async_trait` required for `FromRequestParts` impls |
| hound | 3 | WAV read/write, Cursor<Vec<u8>> for in-memory WAVs |
| wiremock | 0.6 | `MockServer::start()` auto-binds random port |
| figment | 0.10 | Features `env`, `toml`. Error type is 208 bytes |
| async-trait | 0.1 | Required for axum extractors and sap-model client traits |
| serde | 1 | Internally tagged enums: `#[serde(tag = "type")]` |
| hmac + sha2 | 0.12 / 0.10 | HMAC-SHA256 for token signing |

---

## Phase 02 — Live Model Services

### asr-live-fallback

- **Sherpa-onnx `OnlineRecognizer`/`OnlineStream` are not `Send`**: the wrapper structs contain raw pointers to opaque C types, so Rust does not auto-implement `Send`. Each WebSocket connection owns its own recognizer+stream pair and is only accessed from one task at a time, so an `unsafe impl Send for SherpaLiveStream` is sound. The crate overrides the workspace `unsafe_code = "deny"` lint with `#![allow(unsafe_code)]` and documents the safety rationale.

- **Per-stream recognizer creation**: `SherpaLiveEngine` stores `OnlineRecognizerConfig` and creates a fresh `OnlineRecognizer` plus `OnlineStream` for every WebSocket. This matches the task spec but is expensive; a future optimization could share one recognizer across threads using a dedicated worker thread or a pool.

- **sherpa-onnx-sys links dynamic libraries**: `SHERPA_ONNX_LIB_DIR` must point to a directory containing `libsherpa-onnx-c-api.so` and `libonnxruntime.so`. Local builds/tests require these libraries installed. The Dockerfile downloads the pre-built `sherpa-onnx-v1.13.4-linux-x64-shared-lib` release and sets `LD_LIBRARY_PATH`.

- **cargo-chef + workspace crates**: `cargo chef cook` stubs workspace crate sources (it replaces `lib.rs` with an empty file). The Dockerfile restores the real crate/service sources after `cargo chef cook` and before the final `cargo build`. The builder base image was bumped from `rust:1.85-bookworm` (used in the plan template) to `rust:1.91-bookworm` because current `cargo-chef` dependencies require Rust >= 1.86.

- **Model path is configurable**: `LIVE_FALLBACK_MODEL_PATH` defaults to `/models/funasr-mlt-nano`; `PORT` defaults to `8080`. The service validates that the model can be loaded at startup by creating and immediately dropping an `OnlineRecognizer`.

### Phase 02 — Overall Summary

- **Endpoint deviation from sap-model clients**: Services use plan's endpoint spec (`POST /asr` with raw bytes + headers for secondary/tertiary, `POST /diarize` for diarization, `POST /v1/chat/completions` for asr-primary). The sap-model `Http*Client` implementations (currently sending multipart to `POST /transcribe`) need reconciliation in a follow-up. Documented in plan as a known divergence.

- **Service endpoint map**:
  | Service | Endpoint | Request | Response |
  |---------|----------|---------|----------|
  | asr-primary | POST /v1/chat/completions | OpenAI JSON | OpenAI + logprobs |
  | asr-secondary | POST /asr | Raw bytes + X-Language | { text, tokens, language } |
  | asr-tertiary | POST /asr | Raw bytes + X-Language | { text, tokens, language } |
  | diarization | POST /diarize | Raw bytes + X-Num-Speakers | { turns: [{start,end,speaker}] } |
  | asr-live-fallback | WS /stream | ChunkFrame binary | LiveEvent JSON |
  | asr-live-fast-en | WS /stream | ChunkFrame binary | LiveEvent JSON |
  | All | GET /health | — | 200 "ok" |

- **FunASR-MLT-Nano streaming unavailability**: The `OnlineModelConfig` does not support FunASR models. asr-live-fallback uses bilingual zh-en Zipformer (streaming transducer) as the multilingual fallback. If FunASR-MLT-Nano becomes available as a streaming model, only the env var `LIVE_FALLBACK_MODEL_PATH` and config struct need changing.

- **Dockerfile cargo-chef builder Rust version**: The plan template's `rust:1.85-bookworm` was bumped to `rust:1.91-bookworm` because current `cargo-chef` dependencies require >= 1.86.

- **asr-primary (Python)**: vLLM not available on build machine. Implementation passes `python -m py_compile` syntax check and 4 pytest smoke tests (TestClient + mock). Real validation requires GPU and model weights.

- **Docker compose**: 6 model services added to `docker-compose.yml` with ports 8000-8005, volume mounts for `/models:ro`, healthchecks, GPU reservation for asr-primary, `start_period` for model loading delays.

- **fetch-models.sh**: Downloads 8 model archives from k2-fsa GitHub releases (whisper-large-v3, parakeet-tdt, pyannote-segmentation, 3dspeaker-embedding, bilingual zh-en streaming fallback, zipformer-en, silero-vad, LID). Qwen3-ASR documented as Hugging Face manual step. Checksum verification included.

---

## Phase 03 — Passthrough Pipeline (Task 4: transcribe-worker)

- **Integration tests need `--test-threads=1`**: All transcribe-worker integration tests share the live Redis instance at `127.0.0.1:6379`. Multiple tests write to the same `Q_ALIGN_MERGE` stream. The tests clean up the stream via `DEL` at the start of each test, but parallel execution causes races. Run with `cargo test --test integration_test -p transcribe-worker -- --test-threads=1`.

- **Pattern: lib.rs for binary crate testing**: The transcribe-worker binary crate needs `[lib]` section in `Cargo.toml` so integration tests in `tests/` can import `transcribe_worker::handler::process`. Without this, there's no way to test the handler logic from integration tests (Rust binaries don't expose their modules to integration tests).

- **FanInGate mirrors diarize-worker pattern**: The transcribe handler calls `FanInGate::check_and_enqueue` with `stage="transcribe"` and `required_stages=&["diarize", "transcribe"]`. The FanInGate uses `HSETNX` for idempotency — tested via double-redelivery scenario.

- **SapConfig::load() requires sap.toml or SAP_ env vars**: The main binary calls `SapConfig::load()` which looks for `sap.toml` in the working directory or `SAP_REDIS_URL` environment variable. Tests bypass this by connecting directly to `redis://127.0.0.1:6379/`.

---

## Phase 03 — Passthrough Pipeline

### Task 3: diarize-worker (stub diarization + fan-in)

- **Lib+bin pattern for integration tests**: Added `src/lib.rs` with `pub mod handler;` so integration tests in `tests/` can import `diarize_worker::handler::process`. Without `[lib]` section in `Cargo.toml`, the binary crate's modules are inaccessible from integration tests — same pattern as transcribe/align-merge/escalate-reconcile workers.

- **Shared downstream stream requires serial test execution**: The handler hardcodes `Q_ALIGN_MERGE` for the FanInGate downstream key. Multiple integration tests writing to the same stream cause cross-test interference (observed: downstream counts of 2 or 3 instead of expected 1). Fix: each test calls `DEL q:align-merge` at start, and tests run with `--test-threads=1`.

- **Stub diarization uses hound for audio duration**: The handler calls `hound::WavReader::open()` to read sample count and sample rate, computing `duration = num_samples / sample_rate`. This avoids a hard dependency on `sap-audio` (which carries sherpa-onnx native lib requirements). The stub produces exactly one turn (`SPEAKER_00`) spanning 0.0 to the full audio duration.

- **FanInGate mirrors transcribe-worker pattern**: The diarize handler calls `FanInGate::check_and_enqueue` with `stage="diarize"` and `required_stages=&["diarize", "transcribe"]`. Idempotency via `HSETNX` confirmed by double-redelivery test — second call returns `triggered=false` and downstream has exactly one entry.

- **Two Redis connections in main**: The consumer wraps a `ConnectionManager` for stream ops (XREADGROUP, XACK). A separate `ConnectionManager` serves the handler (HSET, FanInGate). `StreamConsumer` does not expose its inner connection, so both are created from the same `redis::Client` — one for consumer, one for handler.

### Task 5: align-merge-worker

- **Lib+bin pattern for integration tests**: Integration tests in `tests/` can only import from library crates. Added `src/lib.rs` that re-exports `pub mod handler; pub mod merge;` so integration tests can call `align_merge_worker::handler::handle_merge()`. The `main.rs` binary imports from the library crate.
- **`uuid` dev-dependency needed for tests**: `JobId` uses `uuid::Uuid` internally, but the test compares `uuid::Uuid::from(job_id)` values. Added `uuid = { workspace = true }` to dependencies.
- **`redis::AsyncCommands` for `xread_options`**: The test's `read_stream_message` helper uses `conn.xread_options()` which requires `use redis::AsyncCommands` in scope. Without it, "no method named xread_options" error.
- **Handler takes `&str` job_id, not `&JobId`**: The handler works with raw Redis hash keys. It receives `job_id: &str` for flexibility (stream messages provide job_id as string). Internally reconstructs `JobId` for the `EscalateReconcileMessage` via `uuid::Uuid::parse_str`.
- **Stub merge logic**: Single pass-through segment spanning full diarization range. Speaker from first turn. Language/text from transcript. Confidence hardcoded 0.99. Fields `escalated: false`, `agreement_score: None`, `flagged_for_review: false`, `hypotheses: None` are stub defaults — will be set by later stages (escalate-reconcile).
- **ACK on failure**: Main loop ACKs even on handler failure to avoid poison-pill redelivery loop. Dead-letter queue integration is future work.

### Phase 03 — Task 6: escalate-reconcile-worker (width=0 passthrough)

- **lib.rs added for integration test**: Binary crate alone cannot be imported from `tests/`. Added `src/lib.rs` re-exporting `pub mod handler;` — same pattern as diarize/transcribe/align-merge workers. Cargo auto-detects lib+bin from `src/lib.rs` + `[[bin]]`; no `[lib]` section needed.
- **No `JobState::set_segments` exists**: Shared crate code must not change. Handler overwrites segments directly via `cmd("HSET").arg(job_key).arg("segments").arg(json)` — matches `append_segments` internals, avoids touching `sap-redis`.
- **Width>0 deliberately unimplemented**: Handler only branches on `escalation_width == 0`; any non-zero width falls through to enqueue without segment mutation. Future phase owns real escalation logic.
- **ACK only after successful handler**: Main loop ACKs after `process` returns `Ok`; on error message left pending for redelivery (avoids data loss on enqueue failure). Differs from align-merge worker which ACKs on failure to avoid poison-pill loop.
- **`entry.get::<String>("data")` needs turbofish**: `redis::streams::StreamId::get<T: FromRedisValue>` can't infer `T` from `let Some(data) = ...` in a `let-else`; explicit `::<String>` required.
- **`SapConfig::load()` returns `Result`**: Return type is `Result<Self, Box<figment::Error>>`; main unwraps via `?` with context, not `.load()` directly.

### Phase 03 — Task 1: Gateway Service

- **axum 0.7 uses `:param` not `{param}` in routes**: Despite axum 0.7.9 switching to matchit 0.7.x, path parameters use `:param` syntax (`/v1/transcriptions/:job_id`), NOT `{param}`. The `{param}` syntax is matchit 0.8+ (future axum 0.8). Route mismatch caused silent 404 — handler never called, no error logged.
- **lib.rs needed for integration tests**: Binary crates can't be imported from `tests/`. Added `[lib]` section to Cargo.toml + `src/lib.rs` re-exporting public modules. Same pattern as asr-secondary worker.
- **Pub/sub race: subscribe before enqueue**: `CompletionBridge::wait_for_completion` subscribes AND waits in one call. If enqueue happens before subscribe, downstream worker may publish before gateway subscribes, losing the message. Added `subscribe_then_wait()` that subscribes first, then runs enqueue closure, then waits. This prevents the race condition in held-connection tests.
- **`GatewayConfig` constructed directly in tests**: Integration tests bypass `SapConfig::load()` (which reads `sap.toml` file). Instead construct `GatewayConfig` struct directly with test values. Port 0 for OS-assigned port.
- **XREAD parsing structure**: Redis `XREAD BLOCK ... STREAMS key $` returns `Bulk([Bulk([key, Bulk([Bulk([id, Bulk([field, value])])])])])`. Deeper nesting than expected — four levels of Bulk wrapping to reach field data. Comments document the unwrap chain.
- **`sap-audio` moved to dev-dependencies**: Not directly used by gateway source code. Kept only in `[dev-dependencies]` for integration test audio generation. Prevents `unused_crate_dependencies` clippy warning.
- **`futures-util` added to dependencies**: `subscribe_then_wait()` uses `StreamExt::next()` on Redis pubsub stream. `futures-util` was not a transitive dependency from `sap-redis` — needed direct dependency.
- **sccache breaks rebuilds**: `RUSTC_WRAPPER=$HOME/.cargo/bin/sccache` (set in workspace `Cargo.toml [build]`) caused "No such file or directory" errors on incremental rebuilds. Used `RUSTC_WRAPPER=""` for test/build commands.

### Phase 03 — Passthrough Pipeline

- **FanInGate already built**: `sap_redis::fanin::FanInGate` was fully implemented in Phase 01 with exactly-once semantics via HSETNX + HMGET. Diarize/transcribe workers just call `check_and_enqueue(job_id, stage, &["diarize","transcribe"], Q_ALIGN_MERGE)`. No gateway coordination needed.
- **CompletionBridge URL hardcoded**: `wait_for_completion` used hardcoded `"redis://127.0.0.1:6379/"`. Fixed by adding `redis_url` field to struct and parameter to `new()`. Gateway and finalize-worker now pass configurable URL.
- **JobState lacked generic setters**: Only had `set_status`/`get_status` for simple fields. Added `set_created_at`, `set_request_json`, `set_webhook_url` for job creation metadata. Follows existing HSET pattern.
- **Binary → lib+bin pattern**: All worker crates needed `src/lib.rs` to expose handler modules for integration tests. `[[bin]]` targets in Cargo.toml use `use crate_name::handler` syntax; tests import via external crate name.
- **Integration tests need `--test-threads=1`**: All worker integration tests and E2E test share Redis streams (q:preprocess, q:diarize, etc.). Parallel execution causes race conditions on stream entry counts. Tests document this requirement.
- **E2E test as workspace member**: Created `tests/e2e/` as a dedicated workspace member with its own Cargo.toml. Depends on all 8 service crates + shared crates. Uses `[[test]] harness = true` for standard test runner.
- **Gateway multipart: axum feature needed**: Added `"multipart"` to workspace `axum` features. Gateway POST /v1/transcriptions accepts `audio` (file) + `request` (JSON) fields via `axum::extract::Multipart`.
- **Workers use separate Redis connections**: Consumer loop pattern: one ConnectionManager for StreamConsumer, another for handler (JobState/StreamProducer/FanInGate need cloned conns). `redis::aio::ConnectionManager` is Clone (Arc-based pool).
- **Webhook: fire-and-forget with best-effort**: `deliver_webhook` in finalize-worker spawns as `tokio::spawn`, retries once on 5xx/timeout, always returns `Ok(())`. Job completion not blocked by webhook failure.
- **Pipeline stages use HSET for done flags**: Preprocess sets `preprocess_done=true` via raw HSET. Diarize/transcribe use FanInGate's HSETNX. All stage flags checked in E2E test for complete traversal verification.

### Phase 05 — Escalation Gate (type-schema prerequisite)

- **`Segment.snr` is an additive diagnostic (deliberate PRD §7 divergence)**: signal-to-noise ratio in dB, `Option<f64>` with `#[serde(default)]`. Must round-trip through the Redis job hash `segments` field — deliberately NOT `skip_serializing`. Downstream consumers that don't care ignore it.
- **`Segment.escalation_failed` semantics**: `bool` with `#[serde(default)]`, set when the secondary model is unavailable during escalation (distinct from `escalated`, which marks the decision to escalate). Placed after `escalated` in field order.
- **Backward compatibility via `#[serde(default)]`**: old serialized segments (pre-Phase-05) deserialize fine — `snr` defaults to `None`, `escalation_failed` to `false`. Round-trip tests cover `escalation_failed` true/false and `snr` Some(12.5)/None.
- **`TranscriptionRequest` gained three optional overrides** (`escalation_width`, `escalation_threshold`, `snr_threshold`, all `Option` + `#[serde(default)]`), stored as `request_json` by the gateway and read back by workers — additive, no migration needed.
- **`SapConfig` model-service URLs**: `asr_primary_url` (127.0.0.1:8000), `asr_secondary_url` (8001), `diarization_url` (8002), all serde-defaulted so existing `sap.toml` files keep working.
- **Model services untouched**: asr-primary/asr-secondary/asr-tertiary/diarization/asr-live-* not modified — they don't construct `Segment` literals and consume config via `SapConfig` fields only when wired up in later phases.

### Phase 10 — SNR estimation (sap-audio)

- **`snr.rs` added**: `estimate_snr` (VAD-segment-based, mask approach) + `estimate_snr_simple` (20ms-frame energy sort, bottom/top 30%). Both `#[must_use]`, return `f64::NEG_INFINITY` for degenerate inputs (empty audio, no speech samples, no noise samples). dB clamped to [-20, 120].
- **Test trap**: a segment covering the entire audio yields noise_count==0 → NEG_INFINITY, not a clean-signal SNR. Clean-signal test needs a real noise-only region outside the segment.
- **Deterministic noise in tests**: sum of two inharmonic sines (731/1283 Hz) — no rand dependency, reproducible.

### earshot VAD migration (ulw task)

- **Replaced energy VAD with `earshot` crate (v1.2.1)**: `sap-audio::vad::VadDetector` now wraps `earshot::Detector`. earshot is fixed 16 kHz mono, exactly 256-sample (16 ms) frames, `predict_f32(&[f32]) -> f32` score in [0,1] (threshold 0.5), sync, model weights compiled into the binary (no runtime downloads). `VadDetector::new()` dropped the `sample_rate` arg (earshot hardcodes 16 kHz); only caller `preprocess-worker` updated (`VadDetector::new()`). `earshot` dep moved from `preprocess-worker` → `sap-audio`.
- **Hand-rolled linear-interp resample**: `io::resample` converts non-16 kHz input to 16 kHz (no external dep). Acceptable for VAD (spectral/energy presence, not fidelity); no anti-aliasing — revisit only if fidelity-sensitive stages ever reuse it.
- **Fresh `Detector::default()` per `detect_speech` call**: keeps the `&self` signature and determinism (preprocess idempotency test depends on same-input→same-output). One-shot per file is correct for preprocess.
- **Hysteresis retimed for 16 ms frames**: min speech 7 frames (~112 ms), min silence 13 frames (~208 ms) — preserves the old 100/200 ms intent (old energy VAD used 20 ms frames).
- **Test fixtures switched sine → speech-like**: neural VAD rejects pure 440 Hz tones (score ~0.46); `io::generate_speech_like` (AM multi-harmonic) scores ~0.7+ and is used by vad/io/preprocess/e2e tests. Silence still yields ~0.15-0.28 → 0 segments.
- **Warm-up**: first ~3 frames show transient scores (context features zero-filled); the 7-frame min-speech gate suppresses spurious segments.

### Phase 05 — Real ASR + Diarization + Escalation Gate (width=1)

- **sap-model clients reconciled to real service contracts** (previously multipart `/transcribe` stubs): `VllmAsrClient` → `POST /v1/chat/completions` (OpenAI format; content uses `{"type":"audio","audio":"<b64>"}` NOT `audio_url`; `text` = join of `choices[0].message.content[].text`; `tokens` from `choices[0].logprobs[]` DIRECT array, confidence = exp(logprob); language hardcoded `"en"` since vLLM returns none; retry 3x 1s/2s/4s). `HttpAsrSecondaryClient` → `POST /asr` RAW WAV + `X-Language` header, response `{text,tokens,language}`, `confidence` = mean(tokens[].confidence) (NO top-level confidence in service response). `HttpDiarizationClient` → `POST /diarize` RAW WAV + `X-Num-Speakers` (only when Some), response wrapped `{turns:[...]}`, field renamed `speaker_label`→`speaker`.
- **`asr-primary` is EXCLUDED from the cargo workspace** (Python/vLLM). The Rust `VllmAsrClient` targets its OpenAI-compatible endpoint; real validation requires GPU (see Phase 02 note).
- **Job-hash contracts** (written by workers, read by downstream): `diarization_result` = bare JSON array `[{start,end,speaker}]`; `transcription_result` = `{"segments":[{segment_id,start|null,end|null,text,language,avg_confidence}],"dominant_language"}`; `segment:{n}:start/end/snr` (f64) + `overall_snr_min/max/avg` from preprocess; `request_json` carries `num_speakers`/`keyterms`/`escalation_*` and is read by preprocess (fan-out hints), align-merge (`escalation_width`), and escalate (thresholds).
- **Merge is segment-level midpoint assignment, NOT token-level**: vLLM emits zero token timestamps, so the plan's token-level merge was adapted. Each transcript segment is assigned WHOLE to the earliest diarization turn containing its midpoint `(start+end)/2` (half-open `[start,end)`). Null-timestamp segments split across turns proportionally by turn duration (char-count). Confidence/snr per segment = arithmetic mean of assigned transcripts.
- **Escalation gate is dual-threshold, strict `<`**: escalate when `avg_confidence < escalation_threshold` OR `snr` is finite and `< snr_threshold`. `snr=None` or non-finite (NEG_INFINITY for all-speech/all-silence) never triggers the SNR branch.
- **width=1 reconcile**: `reconcile_confidence_select` builds primary+secondary `Hypothesis`, sets `escalated=true`, `hypotheses=[primary,secondary]`; secondary wins only on strictly higher confidence (ties → primary). On secondary failure → `escalation_failed=true`, primary text preserved, `hypotheses=[primary]`.
- **Escalated-segment audio**: escalate-reconcile reads `{shared}/{job}/original.wav`, decodes via `sap_audio::io::read_audio`, slices `[start*rate, end*rate]`, re-encodes WAV via `hound` into a `Cursor<Vec<u8>>`. `hound` + `sap-audio` added as deps of escalate-reconcile-worker.
- **cargo fmt drift**: rust 1.97.0's rustfmt reformatted ~50 files (line-joining, import reordering) beyond the logical changes. Cosmetic; committed alongside the feature. Future sessions should run `cargo fmt` first to establish a stable baseline.

### Verifying the full suite (sherpa model services excluded)

- The five sherpa-onnx model services (`asr-secondary`, `asr-tertiary`, `diarization`, `asr-live-fallback`, `asr-live-fast-en`) require native `libsherpa-onnx-c-api.so` + `libonnxruntime.so` (absent locally) and fail to link. Exclude them:
  `RUSTC_WRAPPER="" cargo test --workspace --exclude asr-secondary --exclude asr-tertiary --exclude diarization --exclude asr-live-fallback --exclude asr-live-fast-en -- --test-threads=1`
- E2E tests (`--test passthrough`, `--test escalation`) run the full pipeline through the gateway HTTP API against wiremock model services; `generate_speech_like` (not sine) must be used for test audio because earshot VAD rejects pure tones.

### Phase 06 — Full ROVER Reconciliation (escalation_width=2)

- **ROVER algorithm (`sap-core::rover`)** — NIST SCTK Fiscus 1997, iterative pairwise MSA: primary hypothesis (row 0) is the skeleton; each subsequent hypothesis is Levenshtein-aligned against the primary and merged into the WCN, inserting null (ε) columns for insertions and `None` for deletions. Word identity is case-insensitive + whitespace-normalized. `rover_align(&[&[String]], &[&[f64]]) -> Vec<AlignedColumn>`; `rover_vote(&[AlignedColumn]) -> RoverResult{text, words: Vec<RoverWord{word, vote_margin}>}`. 20 tests.
- **`vote_margin = winner_weight / total_weight`** — actual range is `(0.0, 1.0]`, NOT the plan's prose claim of `(0.5, 1.0]`. The numeric test cases (`vote_three_way_close` → 0.4, `vote_primary_tiebreaker` → 0.5) are authoritative. Tie-break = lowest row index (primary wins ties).
- **Model tags are `"asr-primary"` / `"asr-secondary"` / `"asr-tertiary"`** — DEVIATION from plan's literal `"primary"`/`"secondary"`/`"tertiary"`. Reason: Phase 05 already merged `reconcile_confidence_select` using the `asr-*` prefix; width=2 must stay consistent with width=1 or downstream consumers see two tag schemes.
- **`reconcile_rover` is SYNC, not async** — the plan sketched `async fn ... -> Result<Segment, ReconcilerError>`, but ROVER alignment+voting is pure (no I/O). The HTTP calls happen in the handler via `tokio::join!(secondary, tertiary)`; results are passed in. `reconcile_rover(segment, &SecondaryTranscriptResult, &TertiaryTranscriptResult) -> Segment` is `#[must_use]`.
- **Tertiary client contract** — `POST {base}/asr`, raw WAV body, `Content-Type: application/octet-stream` + `X-Language: {hint}` header, response `{text, tokens:[{text,confidence,start,end}], language}`. The stale `HttpAsrTertiaryClient` (multipart `/transcribe`, reused `SecondaryTranscriptResult`) was replaced by `SherpaOnnxTertiaryClient` + `AsrTertiaryClient` trait returning `TertiaryTranscriptResult`. Error mapping: transport→`service unavailable`, `e.is_timeout()`→`timed out after 30s`, 4xx→`bad request`, 5xx→`server error`, bad JSON→`invalid response format`.
- **`TertiaryTranscriptResult` has NO aggregate confidence** — the service returns only per-token confidence. The hypothesis entry derives it via `mean_token_confidence(tokens)` (0.0 if empty). Secondary/primary tokenize as a single `WordToken` wrapping the whole text (uniform confidence = the model's single confidence value); tertiary tokenizes per-token.
- **`escalation_failed` semantics** — `true` ONLY when both secondary+tertiary fail (or secondary fails in width=1). When tertiary fails but secondary succeeds, width=2 DEGRADES to width=1 (`reconcile_confidence_select`) with `escalation_failed=FALSE` and 2 hypotheses. The plan's E2E assertion "escalation_failed: true on tertiary-down segments" was WRONG and is corrected in `tests/e2e/rover.rs::rover_width2_tertiary_down_fallback`.
- **No `qa_data` field added** — the plan's `build_merged_segment` step mentioned storing per-word margins in `qa_data`, but PRD §7 contract and `Segment` have no such field. Per-word margins surface as `confidence == agreement_score == mean(vote_margins)`; `RoverResult.words` (public) is what Phase 07 will consume for `QaScore::ThreeWay`. `flagged_for_review = mean_margin < 0.7`.
- **`Segment.escalation_failed` already existed** (added in Phase 05) — the plan's "add escalation_failed field" commit item was already satisfied; no schema change in this phase.
- **Config** — added `asr_tertiary_url` (default `http://127.0.0.1:8002`, matches compose). FIXED `diarization_url` default `8002`→`8003` to match `docker/docker-compose.yml` (diarization actually maps to 8003; the old default collided with tertiary's port). No code depended on the wrong default.
- **`process()` signature change ripples** — `handler::process` gained a 4th `tertiary: &dyn AsrTertiaryClient` param. Call sites updated: `main.rs` (2), worker `tests/idempotency.rs` (2), `tests/integration_test.rs` (1 helper + 9 call sites), and e2e `escalation.rs`/`passthrough.rs` (each constructs a dummy `SherpaOnnxTertiaryClient::new("http://127.0.0.1:9")` that is never called for width 0/1).
- **Language hint does NOT propagate from the request** — `VllmAsrClient` hardcodes `language: "en"`, so `segment.language` is always `"en"`; the escalate worker sends `X-Language: <segment.language>` to secondary+tertiary. The request's `language` field is stored in `request_json` but unused by the pipeline. `rover_width2_language_hint_propagation` therefore mounts secondary+tertiary with `X-Language: en` (not `es`), documenting that segment language wins.
- **cargo fmt drift** — `cargo fmt` reformatted 9 files unrelated to ROVER (align-merge/diarize/preprocess/transcribe workers + tests); reverted them (`git checkout`) to keep the phase's diff focused. Pre-existing drift (rust 1.97 rustfmt) remains in those files.
- **Test counts** — sap-core rover 20 (9 align + 11 vote), sap-model tertiary 5, worker 8 reconcile + 8 width-2 integration (plus 14 existing), e2e rover 8. Verify: `RUSTC_WRAPPER="" cargo test --workspace --exclude asr-secondary --exclude asr-tertiary --exclude diarization --exclude asr-live-fallback --exclude asr-live-fast-en -- --test-threads=1`; clippy same excludes with `-- -D warnings`.

### Phase 07 — QA Agreement Scoring / Flagging

- **`agreement_score` stays `Option<f64>` (DEVIATION from plan's `QaScore` enum in the API)**. The plan sketched `agreement_score: { TwoWay: { wer } }`, but PRD §7 contract is `agreement_score: float | null`, Phase 06 already established `confidence == agreement_score == mean(vote_margins)`, and `tests/e2e/rover.rs` asserts `agreement_score.is_f64()`. Resolution: `QaScore` enum lives in `sap_core::qa` as an INTERNAL sum type (`TwoWay{wer}` / `ThreeWay{mean_vote_margin, contested_spans}`); `Segment.agreement_score` stores `score.quality()` — a unified quality in `[0,1]` where HIGHER = better (`1.0 - wer` for 2-way, mean margin for 3-way). This preserves the PRD contract and existing e2e tests while keeping the plan's type.
- **`compute_agreement_score` is 2-way only in practice** — it computes WER from two `TranscriptHypothesis`; its `ThreeWay` arm returns a zeroed placeholder because real 3-way margins come from ROVER alignment, not raw hypothesis text. The 3-way entry point is `compute_three_way_from_margins(&[f64])` (pub, exercised by worker + tests).
- **WER = Levenshtein distance / reference length**, with empty-reference special cases (both empty → 0.0, only reference empty → 1.0). `quality()` clamps `(1.0 - wer)` at 0.0 so `agreement_score` stays in `[0,1]` (WER can exceed 1.0 with many insertions).
- **Contested-span detection** (`sap_core::qa::contested_spans`): margin < 0.6 starts/continues a span; >= 0.6 ends it; spans separated by gap < 2 words are merged; spans shorter than 2 words are discarded (noise); per-span `margin` = mean of its word margins. Core span type (`sap_core::qa::ContestedSpan {start_word_idx, end_word_idx, margin}`) is index-only; the API type (`sap_core::types::ContestedSpan {start_word, end_word, text, margin}`) adds the joined word text. Worker `contested_span_to_api(span, &words)` bridges them.
- **`Segment.contested_spans` uses `#[serde(default, skip_serializing_if = "Option::is_none")]`** — OMITTED from JSON when `None` (2-way + non-escalated), unlike `agreement_score`/`hypotheses` which serialize as `null` (PRD `float | null`, and existing e2e asserts `.is_null()`). The plan's draft test `segment_serde_omits_null_contested_spans` holds; `segment.get("contested_spans")` in e2e uses serde_json indexing (missing key → `Null`), so `.is_null()` works for both absent and null.
- **width=1 now scores via WER** — previously `reconcile_confidence_select` left `agreement_score = None`; Phase 07 computes WER between primary and secondary/tertiary and stores `1.0 - wer` + flag. width=2 degrade paths: tertiary-down → WER vs secondary, secondary-down → WER vs tertiary (both 2-way), both-down → `escalation_failed=true`, no score.
- **`qa_flag_threshold` plumbing** — added `qa_flag_threshold: Option<f64>` to `TranscriptionRequest` (serde default). Worker reads it from `request_json` (same pattern as `escalation_threshold`/`snr_threshold`), falling back to `DEFAULT_QA_FLAG_THRESHOLD = 0.7`. The pre-existing `EscalateReconcileMessage.qa_flag_threshold` field (always `None`, set by align-merge) remains UNWIRED — worker reads `request_json` directly, consistent with how `escalation_threshold` is read. `SapConfig.qa_flag_threshold` (default 0.70) is likewise not consumed by the worker (same latent inconsistency as `SapConfig.escalation_threshold` default 0.05 vs worker's `DEFAULT_ESCALATION_THRESHOLD = 0.8`).
- **`should_flag(&QaScore, threshold)`** (worker `qa.rs`): TwoWay flags when `(1.0 - wer) < threshold`; ThreeWay flags when `mean_vote_margin < threshold`. Conservative default 0.7 → 2-way flags at WER > 0.3, 3-way flags at margin < 0.7. Boundary (`==`) does NOT flag.
- **Deterministic contested-span e2e**: primary confidence `exp(ln(0.4)) = 0.4` (via `start_primary_mock(0.4_f64.ln())`), secondary `"bonjour monde"` @ 0.35, tertiary `"hallo welt"` @ 0.25 → both columns split 0.4/0.35/0.25 → margin 0.4 (< 0.6) → one span `{start_word:0, end_word:1, text:"hello world", margin:0.4}`. Primary's single hardcoded `logprob` entry makes every primary word carry `exp(logprob)` confidence.
- **Struct-literal churn**: adding `contested_spans` to `Segment` (no `Default` derive) forced `contested_spans: None` into ~13 `Segment{...}` literals across 10 crates, plus `qa_flag_threshold: None` into 5 `TranscriptionRequest{...}` literals. `cargo check --workspace --all-targets` is the fastest way to catch stragglers.
- **Test counts**: sap-core qa 11, worker qa 11 + reconcile 2 (WER score, contested spans), e2e qa_scoring 6. Verify: `RUSTC_WRAPPER="" cargo test --workspace --exclude asr-secondary --exclude asr-tertiary --exclude diarization --exclude asr-live-fallback --exclude asr-live-fast-en -- --test-threads=1`; clippy same excludes with `-- -D warnings`.

### Phase 08 — Speaker Labeling (3 Tiers)

- **`num_speakers` → diarization hint was ALREADY wired** before this phase: gateway stores `request_json` → preprocess-worker copies `num_speakers` into `DiarizeMessage` → diarize-worker sends `X-Num-Speakers` → `SherpaDiarizer` sets `clustering.num_clusters`. Task 1's diarize half was a no-op; only the speaker-label-worker count-only (passthrough) path was new.
- **`speaker_enrollments` / `speaker_samples` tables already existed** (migration 002 from Phase 01), including the `speaker_id` index, `ivfflat` vector index, and `UNIQUE(user_id)`. No new migration required for Phase 08.
- **`SpeakerSource` moved from `sap-queue::messages` → `sap-core::types`** (sap-queue already depends on sap-core; `TranscriptionRequest` needs it too). It's now a `#[serde(tag = "type", rename_all = "snake_case")]` enum with `InCluster` / `ExternalApi` / `ExternalPostgres` variants. `SpeakerLabelMessage` dropped its `Eq` derive (the `enrollment_confidence_floor: Option<f64>` field breaks `Eq`). `sap-queue` re-exports `SpeakerSource` for backward-compat.
- **sqlx 0.9 + pgvector 0.4** — pgvector 0.4's `sqlx` feature resolves to sqlx 0.9 (`>= 0.8, < 0.10`), so the workspace must use `sqlx = "0.9"` (not 0.8) or cargo splits `sqlx_core` into two versions and `pgvector::Vector` stops satisfying sqlx's `Type`/`Decode`. sqlx 0.9 API differences hit here: `PgConnection::connect` is now the `sqlx::Connection` trait method (import it); `PgPoolOptions` lives at `sqlx::postgres::PgPoolOptions` (no `sqlx::PgPoolOptions` re-export); `PgRow::get` needs `use sqlx::Row`; and **dynamic (non-`'static`) SQL strings are rejected by the new `SqlSafeStr` bound** — the external-postgres `format!`'d identifier query must be wrapped in `sqlx::AssertSqlSafe(sql)` (identifiers are regex-validated first, so this is the audited path).
- **sherpa-onnx is feature-gated in speaker-label-worker** (`[features] sherpa = ["dep:sherpa-onnx"]`, default OFF). The native `libsherpa-onnx-c-api.so` + `libonnxruntime.so` are only provisioned in the `diarization` Dockerfile via `SHERPA_ONNX_LIB_DIR`; linking them into speaker-label-worker breaks local `cargo test`. `SherpaEmbeddingExtractor` is `#[cfg(feature = "sherpa")]`; without the feature, `main.rs` uses `FailingEmbeddingExtractor` (errors on full-labeling, passthrough still works) and logs a warning. The `EmbeddingExtractor` trait + `MockEmbeddingExtractor` are always compiled.
- **`enroll_speaker` signature DEVIATES from the plan** — plan sketched `enroll_speaker(pool, user_id, display_name, audio_bytes) -> Uuid`, but embedding extraction needs the trait, so it's `enroll_speaker(pool, extractor, user_id, display_name, audio_bytes, audio_path) -> Uuid`. `audio_path` is stored on the sample (empty string for enrollment-time reference samples).
- **Enrollment self-update split** — speaker-label-worker writes a `speaker_matches` JSON array (`SpeakerMatchRecord`) into the job hash (in-cluster tier only), including sliced per-segment WAVs under `{job_id}/segments/label_{i}.wav`. `finalize-worker` reads `speaker_matches` + `request_json` (for `enrollment_confidence_floor`, default 0.95), filters `>= floor`, and fire-and-forget enqueues `q:enrollment-update` AFTER the held-connection pub/sub + webhook spawn. The `q:enrollment-update` consumer (same speaker-label-worker binary) re-reads the floor + cap from `request_json` and calls `in_cluster::apply_enrollment_update` (floor gate → embed → insert → `enforce_sample_cap` evicting oldest/lowest-confidence). The floor is computed twice (finalize + consumer) from the same `request_json` source, so they agree; finalize's fallback is a hardcoded 0.95 const while the consumer's is the worker config default.
- **`MockEmbeddingExtractor` dim is 512** to match the `vector(512)` column. It derives a content-sensitive deterministic embedding (chunked RMS, L2-normalized) so identical audio → identical embedding (cosine 1.0), distinct audio → distinct. NOTE: the real 3D-Speaker model's output dim must match `vector(512)` — if the production model emits a different dim (e.g. 192), the migration column width must change; currently untested against a real model.
- **Identifier sanitization is a manual regex-equivalent** (`is_valid_identifier`), not the `regex` crate — avoids a new dependency; semantics are identical to `^[A-Za-z_][A-Za-z0-9_]*$`. Invalid identifiers are rejected (not escaped) with an error naming the field + value.
- **`SpeakerMatchRecord` + `EnrollmentUpdateMessage.speaker_id` are `uuid::Uuid`** (was `String`) for type safety against the `speaker_samples.speaker_id` FK.
- **cargo fmt drift** — `cargo fmt --all` reformatted ~9 files unrelated to Phase 08 (qa.rs, align-merge/transcribe/diarize workers + tests); reverted via `git checkout` to keep the diff focused. Pre-existing rustfmt drift remains in those files.
- **E2E suite is worker-level, not gateway-level** — `tests/e2e/speakers.rs` drives `speaker_label_worker::handler` + `finalize_worker::handler` + `in_cluster::*` directly against real Redis + pgvector (the gateway path is already covered by `passthrough`/`escalation`). 9 scenarios. Verify: `cargo test --test speakers -- --test-threads=1`; full suite: `RUSTC_WRAPPER="" cargo test --workspace --exclude asr-secondary --exclude asr-tertiary --exclude diarization --exclude asr-live-fallback --exclude asr-live-fast-en -- --test-threads=1`.

### Phase 08 follow-up — embedding dim fix + sherpa deployment wiring

- **`vector(512)` was WRONG → fixed to `vector(192)`.** The 3D-Speaker ERes2Net base model (`3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx`) emits **192-dim** embeddings (`embedding_size=192` in the 3D-Speaker model config; ERes2Net *large* is 256, CAM++ is 192). `migrations/002_sap_schema.sql` now uses `vector(192)`, and `sap_core::enrollment::SPEAKER_EMBEDDING_DIM = 192` is the single Rust-side source of truth (referenced by `MockEmbeddingExtractor`). The live dev DB was migrated in place with `ALTER TABLE speaker_samples ALTER COLUMN embedding TYPE vector(192)` (pgvector 0.8.5 handles cross-dim ALTER; table was empty, ivfflat index rebuilt). No `003` migration file: there is no migration runner (docker-entrypoint-initdb.d runs once on fresh init), so a fresh install gets 192 from 002, and the manual ALTER is documented here for pre-existing DBs.
- **Deploying a different-dim model requires coordinated changes**: the `vector(N)` column (migration), `SPEAKER_EMBEDDING_DIM` (const), and the model at `EMBEDDING_MODEL_PATH` must all agree. A mismatch surfaces as a pgvector insert error ("expected 192 dimensions, not N").
- **sherpa feature is type-checked but not linkable locally** — `cargo check -p speaker-label-worker --features sherpa` verifies `SherpaEmbeddingExtractor`/`extract_blocking` compile, but linking needs `libsherpa-onnx-c-api` + `libonnxruntime` (only provisioned in Docker via `SHERPA_ONNX_LIB_DIR`).
- **`EMBEDDING_MODEL_PATH` is a DIRECTORY, not a file** — matching the diarization service, which builds `{EMBEDDING_MODEL_PATH}/model.onnx`. `speaker-label-worker/src/main.rs` now appends `/model.onnx` the same way (default `/models/3dspeaker-embedding`).
- **Docker wiring** — `speaker-label-worker/Dockerfile` now mirrors the `diarization` Dockerfile: `cargo-chef` base, download prebuilt sherpa-onnx shared libs (`SHERPA_ONNX_LIB_DIR`), `cargo build --release --features sherpa`, and a runtime stage with `libgomp1` + `libstdc++6` (onnxruntime deps) + lib copy for the rpath. `docker/docker-compose.yml` `speaker-label-worker` gained `POSTGRES_URL` (`@postgres:5432`), `SHARED_VOLUME_PATH`, `EMBEDDING_MODEL_PATH`, `./models:/models:ro` + `sap_audio` volumes, and `depends_on: postgres` (healthy).

### Phase 09 — Admin Dashboard (better-t-stack / Next.js + tRPC + Drizzle + better-auth)

- **Data-source mismatch (user-confirmed: "build per plan + document gap")** — the plan assumes the dashboard reads jobs/config from Postgres, but the live pipeline stores job state in Redis (`job:{id}` hashes via `sap-redis::JobState`) and never writes Postgres `jobs`/`job_stages`/`service_config`. `services/gateway` has zero sqlx dep; `dlq-worker` literally says "Postgres update is deferred to a future phase". Only `speaker_enrollments`/`speaker_samples` are written (by `speaker-label-worker`). So the dashboard's jobs/analytics/config pages read Postgres tables that are currently empty/aspirational. The `service_config` table is likewise not consumed by any Rust service (config comes from TOML files + env). All dashboard routes/pages are built and tested against Postgres per plan; a future phase must add write-through for them to show live data.
- **Live sessions have no Postgres schema (by design)** — live-transcription PRD §8: "No new Postgres schema is needed ... session state lives in Redis". Added a forward-looking `live_sessions` table (migration `003`) + `live` tRPC router + page anyway so the admin has a durable query surface; not populated by any service yet.
- **Catalog versions were fabricated** — root `package.json` `catalog` pinned non-existent versions (`@types/react-dom@19.2.6`, `lucide-react@0.525.1`, `@trpc/*@11.8.4`, `next@15.4.8`, `zod@3.25.76`, etc.), so `bun install` failed. Re-pinned to real latest: `next@15.5.25` (kept on 15.x, not 16), `react@19.2.8`, `@trpc/*@11.18.0`, `lucide-react@0.577.0` (kept 0.x, not 1.x), `zod@4.5.4` (scaffold uses zod-4 `z.email()` API), `better-auth@1.7.2`, `typescript@5.9.3`, `dotenv@16.6.1`, `tailwindcss@4.3.3`.
- **`speaker_samples.confidence` is `double precision`, NOT `real`** — migration 002 uses `confidence FLOAT`, which Postgres resolves to `double precision` (float8). The plan's Task 2 spec (`real()`) is wrong; drizzle schema uses `doublePrecision("confidence")` to match the existing table. `embedding` is `vector(192)` (matches `SPEAKER_EMBEDDING_DIM = 192`, not the plan's stale `vector(512)`).
- **Pipeline has 7 stages, not the plan's "8-stage"** — `ALL_STAGE_QUEUES` in `crates/sap-queue/src/streams.rs` = preprocess, diarize, transcribe-primary, align-merge, escalate-reconcile, speaker-label, finalize. The dashboard `PIPELINE_STAGES` mirrors this (7).
- **`drizzle-kit push` avoided** — push would attempt to drop the `ivfflat` index on `speaker_samples.embedding` (drizzle can't express `USING ivfflat ... vector_cosine_ops`). Instead added raw SQL migration `migrations/003_admin_dashboard.sql` (better-auth tables + `live_sessions`) matching the repo's `docker-entrypoint-initdb.d` convention, applied manually to the live DB. The drizzle schema (`admin-packages/db/src/schema/*`) mirrors the DB exactly for querying.
- **Admin host port is 3001, not 3000** — `docker-compose.yml` `gateway` already owns host 3000. Admin maps `3001:3000` (container `PORT=3000`). Dev server also runs on 3001 (`next dev --port 3001`).
- **App package name is `web`, not `@sap/admin`** — the better-t-stack scaffold was flattened from `apps/web` into `admin/` and its package name stayed `web`; root `package.json` filters use `--filter=web`. Left as-is to avoid re-wiring.
- **Scaffold was half-wired** — `admin-packages/api` and `admin-packages/env` were empty shells; `env` had no `exports` map so `@sap-admin/env/server`/`web` didn't resolve; `admin-packages/config/tsconfig.base.json` was missing (referenced by db/ui tsconfigs); `admin/src/tsconfig.json` had a stale `paths` mapping to `../../packages/ui/*` (should be `admin-packages`). All fixed.
- **bun isolates per-package node_modules** — a workspace package importing `drizzle-orm` (or any dep) directly must declare it as its own dependency; transitives are not hoisted. `@sap-admin/api` needed `drizzle-orm` added; `admin` needed `@sap-admin/db` (health route) + `drizzle-orm` (dev, for tests). Also `@sap-admin/db` gained an explicit `"./schema"` export (the `"./*"` mapping resolved `@sap-admin/db/schema` to a non-existent `schema.ts`, not `schema/index.ts`).
- **`tRPC` context** resolves the better-auth session server-side via `auth.api.getSession({ headers })`; `protectedProcedure`/`adminProcedure` enforce auth + `role === "admin"`. Role is a better-auth `additionalFields` column (`user.role`, default `"user"`, `input: false` so clients can't self-elevate).
- **better-auth tables use `timestamp without time zone`** (drizzle default), while SAP domain tables use `timestamptz`. Intentional: matches the drizzle adapter's generated DDL.
- **Router tests** run via `bun test` against the live dockerized Postgres (`createCallerFactory` + a hand-built `Context`). Auth-guard tests (UNAUTHORIZED/FORBIDDEN) throw before touching the DB. `bun test` auto-loads `admin/.env` (DATABASE_URL).

### Phase 09 follow-up — tRPC client, typedRoutes, standalone

- **`createTRPCOptionsProxy` exposes `.queryOptions()` / `.mutationOptions()`, NOT `.useQuery()` / `.useMutation()`** (tRPC 11.18 tanstack integration). Correct client pattern is `useQuery(trpc.x.queryOptions(input))` / `useMutation(trpc.x.mutationOptions())`. The initial delegation told agents to use `.useQuery()`, which does not typecheck — 2 of 4 visual-engineering background agents produced no output at all (jobs, config; rewritten by hand), and the other 2 (analytics, live) needed the pattern corrected. Background agent results were lost ("Task not found") after the session continued.
- **superjson transformer required** — without it, tRPC serializes `Date` → ISO string while the type still says `Date`, breaking `formatRelativeTime`/`formatDateTime`. Added `superjson` to both `initTRPC.create({ transformer })` (api) and `httpBatchLink({ transformer })` (client).
- **live agent missed the page file** — wrote `components/live/live-page.tsx` + `sessions-table.tsx` but not `app/(dashboard)/live/page.tsx`; with `typedRoutes: true` the `/live` route didn't exist and `Link`/typecheck failed. Added the page file.
- **typedRoutes friction** — `const links = [...] as const` breaks `Link href={to}` (literal union vs `Route`); fix is `to: Route` (`import type { Route } from "next"`). Dynamic routes (`/jobs/${id}`) typecheck fine. `reactCompiler` must be nested under `experimental:` (Next 15.5.25 rejects the top-level key). `next build` rewrites `tsconfig.json` `jsx: react-jsx` → `preserve`.
- **Standalone monorepo path** — `output: standalone` with bun workspaces emits `admin/.next/standalone/admin/server.js` (tracing root = repo root). Dockerfile `CMD ["bun", "admin/server.js"]`, `COPY --from=builder /app/admin/.next/standalone ./` + static. No `admin/public/` exists (Next standalone excludes it) — removed the public COPY or docker build fails. Docker build context MUST be repo root (`context: ..`, `dockerfile: admin/Dockerfile`), not the plan's `build: ../admin` — workspace deps need the root `package.json` catalog + `bun.lock` to resolve `@sap-admin/*`. Added a repo-root `.dockerignore` (excludes `target/`, `node_modules/`, `.git/`) which also speeds up the Rust service builds. Smoke-tested standalone locally: `/api/health` → `{status:ok}`, `/jobs` → 307 redirect to `/login`.
- **Router unit tests** use `createCallerFactory(appRouter)` with a hand-built `{ db, user, session }` context (`createContext` drops `...opts`, so no `req`/`resHeaders`/`info`). `tests/` is excluded from the app tsconfig so `next build` skips them (bun test still discovers `*.test.ts` and auto-loads `admin/.env`). `bun:test` types aren't in tsc — tests are bun-only.
- **`.env` untracked** — `admin/.env` (dev secret) is gitignored + removed from the index; `admin/.env.example` is the committed template.

### Phase 09 e2e — Playwright requires Node.js (unavailable in this env)

- **Playwright test runner cannot run under bun.** The environment has no Node.js (`node --version` → absent); only bun. `bunx playwright test` executes Playwright's CLI under bun, and its esbuild-based test loader fails silently ("BuildMessage {}" / "Error: No tests found", 0 tests even for a plain `.js` spec). This is an environment limitation, not a code defect.
- **E2E suite is written and committed** (`admin/playwright.config.ts` + `admin/tests/e2e/dashboard.spec.ts`, 3 specs: unauthenticated redirect, register→login→browse, jobs-list→detail). To run on a machine with Node: `cd admin && bunx playwright install chromium && bunx playwright test`. `webServer` uses `bun run dev` (not `next start` — `next start` errors under `output: standalone`, must use `node .next/standalone/admin/server.js` instead).
- **`tests/` is excluded from the app tsconfig** so `next build` skips the `bun:test` router tests and Playwright specs (neither is typechecked by tsc; each runner handles its own files).

### Phase 10 — Containerization (reconciled to repo state)

- **Plan 10 was stale** — written 2025-07-20 assuming `sap-*` binary names, gateway on `:8080`, per-service `/etc/sap/config.toml`, and 12 services. Reality (post-Phase-09): Rust packages are `gateway`/`preprocess-worker`/… (no `sap-` prefix), gateway on `:3000`, admin on `3001:3000`, model services bind `8080` internally (host `8001`–`8005`), and there are 19 services (incl. `dlq-worker` + 5 live services). All 16 Dockerfiles + full dev compose already existed. The plan was rewritten to match (see `plans/10-containerization.md` reconciliation table) before implementation.
- **Workers are pure Redis consumers — no HTTP server.** The original plan's Task 6 assumed `curl localhost:9101/health` on every worker, but workers had no HTTP server (only `dlq-worker` had a bare axum `/health`). Added a lightweight axum `/health` (bare `200`, liveness-only) to all 7 workers using the `dlq-worker` pattern, bound to `HEALTH_PORT` (9101–9107), spawned via `tokio::spawn` before the consume loop. No external dependency (airgap requirement).
- **Worker health ports are NOT published to the host** (internal-only, matching the original plan's "no host port mappings for workers"). The smoke test therefore probes worker `/health` via `docker compose exec <svc> curl localhost:PORT/health` in compose mode, and skips them in swarm mode (covered by `docker service ls`). Host-reachable checks cover gateway/model/dlq/admin only.
- **Config loading is inconsistent across services** — `gateway`/`preprocess`/`transcribe`/`diarize`/`escalate-reconcile` read `sap.toml` + `SAP_*` env via `SapConfig`; `align-merge`/`finalize`/`dlq`/`speaker-label` read `REDIS_URL`/`POSTGRES_URL` directly. `SapConfig` ignores `REDIS_URL` (expects `SAP_REDIS_URL`, `redis_url` has no default), so the pre-existing compose (`REDIS_URL`) would have crashed `transcribe`/`diarize`/`escalate-reconcile` and silently misconfigured `preprocess`. Fixed in compose + stack by setting the env var each service actually reads. Standardization on `SAP_*` (migrate the 4 direct-env services) is the recommended follow-up — see `docs/configuration.md`.
- **Model-service URL defaults are wrong for Docker.** `SapConfig` defaults `asr_*_url`/`diarization_url` to `127.0.0.1:8000..8003`, but inside the network the services live at `asr-primary:8000`, `asr-secondary:8080`, `asr-tertiary:8080`, `diarization:8080`. Compose + stack now override via `SAP_ASR_*_URL`/`SAP_DIARIZATION_URL` (the old compose set none of these — the async pipeline would have called `127.0.0.1` from inside containers).
- **Only `asr-primary` is GPU** in the reconciled baseline — sherpa-onnx services (`asr-secondary`/`asr-tertiary`/`diarization`/`asr-live-*`) run CPU (`use_gpu=false`). Stack uses `generic_resources` for `asr-primary`; compose uses `deploy.resources.reservations.devices`.
- **`docker/config/*.toml` are dead placeholder stubs** (comment-only, predate the env-var config decision). Nothing reads or mounts them. Left in place; documented as unused in `docs/configuration.md`.
- **`live-gateway`, `fallback-ingest`, `live-correction-worker` have `src/` but no Dockerfile** — they belong to live-system phases (12–15). Deferred (Task 8 optional). `asr-live-fallback`/`asr-live-fast-en` already have Dockerfiles + are in compose/stack.
- **Workers needed `curl` added** to the runtime stage for `HEALTHCHECK` (the 6 simple workers only installed `libssl3 ca-certificates`; `speaker-label`/`dlq` already had curl). Also corrected the baked `ENV REDIS_URL` → `ENV SAP_REDIS_URL` in the 4 `SapConfig`-based worker Dockerfiles.
- **`docker stack config` validates the new stack** (Docker 29.7.1); compose `version:` key is obsolete-but-ignored (pre-existing). YAML anchors (`x-sap-worker-deploy` + `<<:`) are supported by compose-go.

## Phase 11 — Integration docs, security review, lint pass

### API contract vs PRD §7 divergence (important)

The **implemented** gateway contract diverges from `prds/transcription-pipeline-v2.md` §7. Docs and `tests/integration/api_contract.rs` pin the *actual* shape (authoritative = `sap-core` types):

- **Response** (`TranscriptResult`): `{ job_id, segments, dominant_language, duration_seconds, completed_at }` — PRD §7 only sketched `{ segments: [...] }`.
- **`Segment`**: has `snr`, `escalation_failed`, `contested_spans` (extra); has **no** `channel` and **no** `keyterms` fields (PRD v2 added both; neither is implemented).
- **Request** (`TranscriptionRequest`): `num_speakers` is `Option<u32>` (not `{min,max}`); `prompt`/`find_replace`/`mode`/`filter_filler_words`/`speaker_labels`/`replace_labels_in_transcript`/`channel_speakers` are **not implemented**. Real request is `audio_path` (required but overwritten) + `num_speakers`, `keyterms`, `language`, `webhook_url`, `escalation_width`, `escalation_threshold`, `snr_threshold`, `qa_flag_threshold`, `speaker_source`.

### Security fixes (see docs/security.md for the full report)

- **Webhook SSRF**: `sap_core::security::validate_webhook_url(url, allow_private)` rejects non-`http(s)` schemes + private/loopback/link-local IPs. Private-host blocking is gated behind `SAP_ALLOW_PRIVATE_WEBHOOK_URLS` (default false) so the e2e suite (wiremock on `127.0.0.1`) can still deliver local webhooks. `finalize-worker` drops the redundant re-validation but disables reqwest redirects (redirects are the residual SSRF vector).
- **sap-auth fail-closed**: `get_signing_key()` now returns `Err` when `SAP_AUTH_SECRET` is unset/empty in production (was a hardcoded fallback). A fixed key is used only under `#[cfg(test)]`.
- **admin env fail-closed**: `@sap-admin/env` `BETTER_AUTH_SECRET` (min 16) and `DATABASE_URL` are required (no insecure `dev-secret`/`postgres:password` defaults). `BETTER_AUTH_SECRET_FILE` is supported for Docker secrets.
- **Swarm secret**: `docker-stack.yml` admin now uses `better_auth_secret` Docker secret (create via `docker secret create better_auth_secret <file>`), replacing the hardcoded `dev-secret-change-in-prod`.
- **`admin/.env` secret in git history**: `BoOVS85b8pWpKYyIKeMEuUgWZ8ToNTr5` was committed at `461b403`. File is now gitignored/untracked, but **rotate it** — it remains in history.

### Integration test crate (`tests/integration/`)

New workspace member. `api_contract.rs` is the runnable (verified) schema-conformance suite (8 tests, no infra). `full_stack.rs`, `crash_full.rs`, `speakers_full.rs`, `live_full_stack.rs` are `#[ignore]`d full-stack harnesses (require `docker compose up` + model weights; no GPU/models in this env). The runnable worker-level/gateway-level equivalents already live in `tests/e2e/` (`passthrough`, `escalation`, `rover`, `qa_scoring`, `speakers`).

Run the verifiable integration test: `cargo test -p integration --test api_contract`.

### Turbo / JS tooling fixes

- **`admin/turbo.json`**: removed invalid `ui: "tui"` key (Turbo 2.10 rejects it) and added `extends: ["//"]` (Turbo 2 requires it on nested configs). These blocked `bun run typecheck`/`lint` entirely.
- **`packageManager`**: root `package.json` gained `"packageManager": "bun@1.3.14"` (Turbo 2 requires it).
- **`@types/node`**: `@sap-admin/env` had no `@types/node` (bun isolates per-package node_modules), so `process`/`node:fs` were untyped. Added `@types/node: ^20` (needed by the new secret-file support).

### Pre-existing, not fixed (out of scope)

- `bun test` still fails on `admin/tests/e2e/dashboard.spec.ts` — Playwright cannot run under bun (no Node.js in this env). Documented in Phase 09; unchanged.
- `cargo clippy --workspace -- -D warnings` passes **without** the sherpa-service exclusions (those are only needed for `cargo test` linking). Verified full-workspace clean.
- The `unused manifest key: build` cargo warning (`[build] rustc-wrapper` in Cargo.toml, belongs in `.cargo/config.toml`) remains — pre-existing, documented in Phase 01.

## Phase 12 — Live Gateway Sessions

### Plan code was a loose reference — real crate APIs differ

The plan's snippets (plan §12) assumed APIs that don't exist. Adapted to the actual crates:

- **sap-auth**: no `TokenValidator` / `mint_live_session_tokens` / `AccessToken::expires_at` / `token.session_id()`. Real API: `mint_tokens(&SessionId) -> (AccessToken, RefreshToken)`, `validate_access_token(&AccessToken) -> SessionId`, `AccessToken(pub String)` tuple struct, `TokenConfig::default()` exposes the 2h/24h TTLs (used to compute `*_expires_at`). Query-param extraction via `middleware::extract_token_from_query`.
- **sap-live-core**: `parse_frame` returns `(ChunkFrame, usize)` (not bare `ChunkFrame`); `ChunkFrame.flags` is a `u8` with `is_end_of_stream()` (no `flags.end_of_stream()`). Reused `types::{SessionId, SessionState}` and `events::LiveEvent::Ack` instead of redefining them (plan redefined all three).
- **sap-redis**: has no session store → `SessionStore` built inside `live-gateway` (Redis hash `session:{id}`, fields `state`/`created_at`/`access_token_hash`/`config`).

### Deviations

- **`[lib] name = "live_gateway"`** — hyphens illegal in lib target names (plan/instruction said `live-gateway`).
- **WATCH/MULTI needs a dedicated connection**: `ConnectionManager`/`MultiplexedConnection` do not safely support WATCH. Used `Client::get_tokio_connection()` (single non-multiplexed `aio::Connection`) for the state machine. `get_tokio_connection()` is **deprecated** in redis 0.25.5 but is the only non-multiplexed async connection — guarded with `#[allow(deprecated)]` + a doc comment.
- **`Cmd::exec_async` doesn't exist in redis 0.25.5** — used `Cmd::query_async` for WATCH/HGET/MULTI/HSET/EXEC/UNWATCH.
- **`std::env::set_var` is `unsafe` in edition 2024** — tests must set `SAP_AUTH_SECRET` (sap-auth fail-closed outside `#[cfg(test)]`), done via a `Once`-guarded `unsafe` helper with `#[allow(unsafe_code)]`.
- **Batched frames**: docs/live-api.md says one WS message may batch multiple frames. ws.rs keeps a per-connection byte buffer + `drain_frames` (mirrors `asr-live-fallback`), feeding each parsed `ChunkFrame` to the handler. The plan assumed one frame per message.
- **Duplicate guard extended**: the plan only checked `pending.contains_key(seq)`; a stale `seq < watermark` would sit in `pending` forever and block the contiguous-flush loop. Added `seq < watermark` → skip.
- **Ack via `LiveEvent::Ack`** (sap-live-core `events.rs`, serde tag `"type"`), not a bespoke `WsEvent` enum.
- **`progressive_offline_quality` persisted**: plan's `SessionRecord.config` was just `RollingCorrectionConfig`; stored as `SessionConfig { rolling_correction, progressive_offline_quality }` (acceptance requires the flag be persisted).
- **ws.rs single-socket `tokio::select!`** instead of the plan's "split + spawn send task" (that split doesn't compile: Pong needs the sink moved into the task). Matches `asr-live-fallback`.
- **`unused_crate_dependencies` is inert**: no `[lints] workspace = true` anywhere in the repo, so `sap-redis` (unused — own store built) and `futures-util` (only used by the test client) in `[dependencies]` don't fail the build.

### Known limitation (accepted)

Chunk reordering is correct for the Phase-12 single-connection-per-session assumption. The recorder append happens *outside* the reorder lock, so two **concurrent** connections to the *same* session could interleave file appends out of order. The plan explicitly assumes one connection per session ("For Phase 12, there is typically one connection per session"); multi-connection ordering is a future concern.

### E2E test

`services/live-gateway/tests/live_gateway_sessions.rs` runs the lib **in-process** (no testcontainers — not in the repo; matches `tests/e2e` convention) against local Redis at `redis://127.0.0.1:6379/`. `sap-live-core` is in `[dependencies]`, so no dev-dep addition was needed for the chunk-frame constants.

## Phase 13 — Live ASR: Turn Detection & Language Routing

### Plan code was a loose reference — real crate APIs differ (same as Phase 12)

The plan's snippets assumed APIs that don't exist. Adapted to the actual crates:

- **earshot 1.2.1 has no `Vad`/`VadConfig`/`VadDecision`** — the plan's sketch names types that don't exist. Real API: `earshot::Detector` with `predict_f32(&[f32; 256]) -> f32` (exactly 256 samples = 16 ms @ 16 kHz, samples in `[-1,1]`, score `>0.5` = voice) and `reset()`. `Detector` does NOT implement `Debug` → manual `Debug` impl in `turn_detector.rs` (drops the `detector` field).
- **Pure sine waves don't trip earshot** — a 440 Hz sine at ±0.5 crosses the voice threshold too late/never. Tests use a 240 Hz **sawtooth** (`0.5 * (2*phase - 1.0)`) which the VAD classifies immediately. Documented in the turn-detector test fixture.
- **sherpa-onnx 0.1.13 LID is Whisper-based, has no confidence** — `SpokenLanguageIdentification` takes `SpokenLanguageIdentificationConfig { whisper: { encoder, decoder, tail_paddings } }` (encoder+decoder ONNX, NOT a single `model.onnx`), `create() -> Option<Self>`, `create_stream() -> OfflineStream`, `compute(&stream) -> Option<SpokenLanguageIdentificationResult { lang: String }>`. There is **no `confidence()` method** — `SherpaLanguageIdentifier` emits the constant `SHERPA_LID_CONFIDENCE = 1.0`; the `min_confidence` gate stays in place for future confidence-bearing backends.
- **`SpokenLanguageIdentification` is `Send` but not `Sync`** → wrapped in `Arc<Mutex<_>>`; model work runs on `spawn_blocking`.

### `sherpa-onnx` is optional (feature `sherpa`)

sherpa-onnx-sys links `libsherpa-onnx-c-api.so` + `libonnxruntime.so`, absent in local dev (Phase 02 finding). If it were a hard dep, `cargo test -p live-gateway` would fail to **link** locally. Solution (matches `speaker-label-worker`): `sherpa-onnx = { workspace = true, optional = true }` + `[features] sherpa = ["dep:sherpa-onnx"]`. The `SherpaLanguageIdentifier` type + its impl are `#[cfg(feature = "sherpa")]`; the trait, `LidConfig`, `CachedLanguageIdentifier`, and the mock are unconditional. Local `cargo test -p live-gateway` builds with the feature off → LID is `None` → every turn routes to fallback (the plan's "LID unavailable → graceful degradation"). `cargo check --features sherpa` type-checks (no link); the Docker build enables it.

### `LiveEvent` schema extended (breaking)

`sap_live_core::events::LiveEvent` gained fields to carry turn-boundary info for Phase 15/25:
- `TurnStart { language: String }` → `TurnStart { language: Option<String>, confidence: Option<f32>, ts: f64 }`
- `TurnEnd` (unit) → `TurnEnd { ts: f64 }`

One construction site fixed (`asr-live-fallback/src/handler/event.rs` `into_live_event`). This is the single client-facing schema (docs/live-api.md); the plan's bespoke `partial`/`final` event types and `WordRef.index` were **not** created — the model services already emit `LiveEvent` JSON (`partial_text`/`final_text`/`ack` tags), which `event_relay::parse_model_message` reuses unchanged. `WordRef` (no `index`) passes through verbatim; the ASR models emit no word refs today, so `index` is a Phase 15 concern.

### Config: `LIVE__` env nesting

figment's `Env::prefixed("LIVE__").split("__")` maps `LIVE__SECTION__KEY` → `section.key` (lowercased). Gotcha: `Env::prefixed("LIVE")` or `prefixed("LIVE_")` produces a leading `.`/`_` that figment's empty-segment check rejects. `TurnDetectorConfig` initially lacked per-field `#[serde(default)]`, so a *partial* env override (`LIVE__TURN_DETECTOR__SILENCE_THRESHOLD_MS=400`) failed deserialization with `MissingField` — added `#[serde(default = "...")]` on all three fields (plan had them; the initial module missed them).

### Turn pipeline design

`turn_pipeline.rs` owns the per-session VAD state machine + transcript, spawning one tokio task per turn that runs LID → `select_model` → `connect` (with fast→fallback degradation) → streams. The bidirectional model WS is handled by `ModelConnection::split()` (added) into a `SplitSink`/`SplitStream`, so audio forwarding and event reading interleave in a `tokio::select!`. The gateway **re-frames** audio with its own per-turn sequence numbering (0,1,2…) and sends an `FLAG_END_OF_STREAM` frame at turn end to force the model to finalize. The LID buffer (~1s lookback) is used **only** for LID, never forwarded to the ASR model (the model receives speech from `TurnStart` onward; the pre-speech lookback is silence).

### Transcript persistence deferred

`TranscriptAccumulator` is in-memory per session (guarded by `Arc<Mutex<_>>`). The plan's "store in Redis under `session:{id}`" is deferred to Phase 15 (rolling correction), which will define the exact format; `TurnTranscript.model_type`/`TurnTranscript` would need `Serialize`/`Deserialize` to persist, and the consumer isn't built yet.

### Tests

- Module tests run locally: `turn_detector` (10 inline), `language_id` (6), `model_router` (8), `event_relay` (7), plus config (2). `services/live-gateway/tests/live_asr_integration.rs` runs the pipeline end-to-end **in-process** with a mock ASR model WS server (emits `partial_text`/`final_text`), asserting `turn_start` → partials → `final_text` → `turn_end` over the client WS. No Docker needed.
- `tests/e2e/live_asr.rs` is docker-gated (`#[ignore]`, connects to the real `live-gateway` + `asr-live-fast-en` + `asr-live-fallback`). Audio generated programmatically (sawtooth/silence) — the plan's `.wav` fixtures were skipped (a generation script adds no value over programmatic synthesis).
- `model_router` module implementation was authored but its test file was left with **zero tests** after a parallel agent hit the tool-call limit (stuck polling for the concurrently-authored `language_id::LidResult`); the 8 routing tests were written directly afterward.

## Phase 14 — Async Handoff & Retention

### `SessionState::Submitted` added to `sap-live-core`

The plan's state table references a `submitted` state, but `sap_live_core::types::SessionState`
only had `Open`/`Closed`/`AwaitingCloseAndProcess`/`Expired`. Added `Submitted` (plus the
`session_store` wire mapping and state-machine transitions). No other crate exhaustively matches
`SessionState`, so the additive variant is safe.

### Closed-path submit transitions `closed → submitted` (deviation)

The plan says a closed session "stays closed" after submit, with `job_id` stored on the session.
Kept the state as `closed` the retention reaper would delete the recording while the async job is
still in flight (the reaper targets `closed` sessions past TTL). Instead, submitting a closed
session transitions it to `submitted`, which both makes re-submit idempotent (hits the `submitted`
branch) and shields the in-flight recording from the reaper. Acceptance criteria do not require
"stays closed".

### Job record includes `request_json` (deviation from plan field list)

The plan's Task 4 job-record field list (`status`, `source`, `session_id`, `webhook_url`,
`escalation_width`, `keyterms`, `speaker_source`, `num_speakers`, `created_at`) omitted
`request_json`. Every downstream stage reads `request_json` (the full `TranscriptionRequest`) for
`num_speakers`, `keyterms`, `escalation_width`, `escalation_threshold`, `speaker_source`, etc.
Writing only the listed fields would break the pipeline (preprocess-worker falls back to an empty
request, dropping speaker/keyterm hints). The job record therefore writes `status`, `created_at`,
`request_json`, `webhook_url` (mirroring the async gateway) plus the new observability fields
`source = "live_session"` and `session_id`.

### Recording format: raw PCM → WAV at handoff (deviation)

The live recording (`recording.raw`) is 16 kHz mono 16-bit little-endian PCM (see
`docs/live-api.md`). The async pipeline's `sap_audio::io::read_audio` is hound-based and requires a
WAV header, so a raw PCM file cannot be read directly. Rather than changing the recorder (which
feeds the in-memory live pipeline and is consumed nowhere else), the handoff converts the raw
recording to `recording.wav` (`sap_audio::io::write_wav`) and enqueues the `.wav` path in
`PreprocessMessage`. The plan's `audio_path = …/recording.raw` expectation is therefore adjusted to
`…/recording.wav`. Sample rate is fixed at 16 kHz (documented in the handoff module).

### `closed_at` timestamp added on close

The reaper computes age from a `closed_at` hash field, which did not previously exist. The
state machine's `close_session` now writes `closed_at` (RFC3339) atomically during the
`open → closed` transition. The reaper skips sessions lacking a parseable `closed_at`.

### Reaper tombstone keeps the session hash (deviation)

The plan's reaper step "DEL `session:{id}` … then set an expired tombstone" would leave a
tombstone hash with only `state`, which the strict `SessionStore::load_session` (requires
`created_at`/`access_token_hash`/`config`) would reject. Instead the reaper HSETs `state=expired`
in place and sets `EXPIRE 3600` on the key, leaving the other fields intact so `load_session`
still returns `SessionState::Expired` during the tombstone's lifetime. Handoff/job_id suffix keys
are deleted separately.

### Docker shared-volume mount path mismatch (fixed)

live-gateway mounted `sap_audio` at `/data/audio` while the async workers/gateway mount it at
`/tmp/sap-audio`, so the handoff's `PreprocessMessage.audio_path` would not resolve inside the
preprocess-worker. Aligned live-gateway to mount at `/tmp/sap-audio` with
`SAP_SHARED_VOLUME_PATH=/tmp/sap-audio`.

### Auth: submit-for-processing is Bearer-authenticated

The plan says "same sap-auth middleware as all live-gateway routes", but the existing
create/get-session routes are unauthenticated (auth is token-based via WebSocket). The new endpoint
uses the existing `AuthenticatedSession` extractor (Bearer access token) and cross-checks the token's
session against the path, matching the WebSocket handler's `path_sid != validated_sid` guard.

### State-machine `close_session` replaces `transition_to_closed`

`transition_to_closed` was replaced by `close_session`, which atomically (WATCH/MULTI/EXEC with a
bounded retry loop) dispatches `open → closed`, `awaiting_close_and_process → submitted`, or a no-op
for already-terminal states. The retry loop (not a single EXEC-then-bail) is required so two
concurrent closes yield exactly one auto-fire (the loser re-reads `submitted` and no-ops). The
WebSocket close handler now finalizes the recording *before* `close_session` so the file is complete
on disk before auto-fire reads it.

### E2E retention tests rely on `closed_at` backdating

The reaper TTL is validated to `[3600, 86400]` (can't use a 2s TTL as the plan's E2E sketch
suggested). The docker-gated E2E retention tests instead HSET `closed_at` two hours in the past and
poll for the `expired` tombstone (reaper interval defaults to 300s).

## Phase 15 — Rolling Correction

### Correction span contract uses char offsets, not word timestamps

The plan (Task 4/5) specifies word-timestamp spans (`from_word_ts`/`to_word_ts`/`kind`), but the
fast ASR tier emits no word-level refs (`word_refs` is `None` today) and vLLM returns no token
timestamps. Existing `sap-live-core::events::CorrectionSpan` already used char offsets
(`start_char`/`end_char`/`old_text`/`new_text`), so correction spans are char-offset into the
fast-tier window text; the edit kind is implicit (replace/insert/delete via `old_text`/`new_text`
emptiness). The plan's `CorrectionKind` enum is dropped. This was a confirmed decision (see
`docs/live-architecture.md` "Known spec/code discrepancies").

### `LiveEvent::Correction` gained an optional `window`

Added `CorrectionWindow { start_ts, end_ts }` and `window: Option<CorrectionWindow>` to the
existing `Correction { spans }` variant so the client can map spans back to the re-decoded audio
range. `#[serde(skip_serializing_if = "Option::is_none")]` not used — the field is always
`Some` in practice but `None`-tolerant for the existing round-trip test.

### Turn publishing was deferred from Phase 13 and added here

Phase 13's `TranscriptAccumulator` was in-memory only (DISCOVERIES Phase 13); the plan's
"publish `turn_end` to `session:{id}:turns`" never landed. This phase threads a
`redis::aio::ConnectionManager` into `TurnPipeline`/`run_turn` and publishes a `TurnMessage`
(`session_id`/`turn_id`/`start_ts`/`end_ts`/`duration_seconds`/`text`) on every turn end
(including the connect-failure branch with empty text). Publishing is unconditional — the worker
filters by session config, so the gateway doesn't read config on the hot path.

### `levenshtein_align`/`AlignmentOp` were private; now `pub`

`crates/sap-core/src/rover.rs` had `fn levenshtein_align` + `enum AlignmentOp` (private). Exposed
as `pub` with doc comments for the differ. `AlignmentOp` derives `Clone + Copy + PartialEq + Eq + Debug`.

### Session config duplicated in worker (deserialize-only mirror)

`live-gateway` owns `SessionConfig`/`RollingCorrectionConfig`/`RollingCorrectionMode`; the worker
can't depend on the gateway crate (binary). Rather than move the types into `sap-live-core` (which
already has a *different*, unused `RollingCorrectionConfig` in `types.rs`), the worker defines a
deserialize-only mirror of the gateway's JSON in `config.rs`. `RollingCorrectionMode` is the serde
`snake_case` enum; `trigger_mode()` maps it to `TriggerMode { WindowLifetime(f64) | TurnCount(u32) }`.

### `Token`/`PrimaryTranscriptResult` live in `sap-model`, not `sap-core`

The plan's `use sap_core::types::Token` is wrong — `Token`/`PrimaryTranscriptResult` are in
`sap_model::asr_primary`. The corrector returns `PrimaryTranscriptResult` directly (no redundant
`CorrectionResult` wrapper). The plan's `language_hint` param is dropped because
`VllmAsrClient::transcribe` takes only `(audio_bytes, keyterms)` and vLLM hardcodes language `"en"`.

### Levenshtein tie-break produces non-positional spans for replace+insert

Unit-cost `levenshtein_align` (Match > Sub > Delete > Insert backtrack) aligns `"the quick fox"` →
`"the fast brown fox"` as `insert "fast"` + `quick→brown` (cost 2), NOT the plan's expected
`quick→fast` + `insert "brown"`. Both are valid minimal edit scripts and applying either yields the
accurate text; the plan's test-5 expectation was corrected to match actual Levenshtein output.
Changing the tie-break would affect Phase-06 ROVER voting, so it is intentionally left as-is.

### Correction relay uses a single global PSUBSCRIBE

The plan's per-session subscribe/unsubscribe lifecycle (Task 5 tests) is replaced with one
`PSUBSCRIBE session:*:corrections` task that forwards to whatever sessions currently have open
WebSocket connections (dropping silently when none). Simpler, and the "disabled session" case is
naturally handled (the worker never publishes corrections for disabled sessions). Relay core
(`parse_correction`/`extract_session_id`/`correction_to_event`/forward) is unit-tested in-process.

### Distributed lock for multi-worker safety

`acquire_lock` does `SET correction:{id}:lock 1 NX EX 30` around the correction pipeline so
multiple workers subscribed to the same `session:*:turns` pattern don't double-correct a window.

### Worker not yet in docker-compose; E2E is docker-gated

`live-correction-worker` has no Dockerfile/compose entry (deferred, DISCOVERIES Phase 11). The E2E
test (`tests/e2e/live_correction.rs`, `#[ignore]`) is written against the live stack and needs the
worker started separately with `SAP_ASR_PRIMARY_URL` pointed at a controllable endpoint. Scenarios
5–7 (controlled replace/insert/delete spans, asr-primary unavailability) are covered at the unit
level (corrector wiremock + differ suites) since a docker E2E can't swap the worker's
`asr_primary_url` to a test-controlled wiremock.

### Recording format: 16 kHz mono 16-bit PCM (hardcoded)

`SAMPLE_RATE = 16_000` / `CHANNELS = 1` are constants in the worker (`main.rs`) and match the
system-wide live audio format (docs/live-api.md). No per-session sample rate is stored in Redis
(the gateway's `SessionConfig` has no rate field), so the worker assumes the standard.

### Pre-existing test/lint drift (not fixed, out of scope)

- Reaper tests scan `session:*` globally and race other session-creating tests under parallel
  execution — flaky unless `--test-threads=1` (pre-existing, Phase 14).
- `cargo fmt --check` reports drift in `crates/sap-core/src/security.rs`,
  `services/gateway/src/routes.rs`, `services/gateway/tests/*`, `tests/{e2e,integration}/*` —
  pre-existing, untouched.
- `cargo test --workspace` fails to link `asr-live-fallback`/`asr-live-fast-en` locally
  (missing native `libsherpa-onnx-c-api`/`libonnxruntime`; Docker-only).

### Phase 16 — Authentication System (HMAC tokens)

- **`SessionId` lives in `sap-live-core`, not `sap-core`** as the plan assumed. `sap-auth`
  depends on `sap-live-core` (already the case in the Phase 01 scaffold).
- **No `sap_redis::RedisOps` trait exists.** The plan referenced it, but the codebase uses
  `redis::aio::ConnectionManager` directly everywhere (`SessionStore` convention). `sap-auth`
  token functions take `&mut ConnectionManager`; refresh tokens are stored at
  `refresh_token:{hex}` as JSON `{"session_id","exp"}` with `EX = refresh_token_ttl`.
- **Phase 01 scaffold was replaced, not extended.** The scaffold minted *stateless* HMAC
  refresh tokens with hex signatures and no prefix. Phase 16 implements the plan spec:
  `sap_at_v1.<base64url_payload>.<base64url_sig>` access tokens and opaque
  `sap_rt_v1.<32_byte_hex>` refresh tokens persisted in Redis (revocable). Added `base64`
  and `getrandom` to workspace deps (both already cached locally).
- **`AuthConfig::from_env()` fails closed** (panics) on missing/empty/<32-byte key; the
  panic is the security invariant. `try_from_env()` returns `Result` for testability. Added
  `SAP_AUTH_ACCESS_TOKEN_TTL` / `SAP_AUTH_REFRESH_TOKEN_TTL` env overrides (seconds) so the
  E2E test can use 5s/30s lifetimes; defaults remain 2h/24h.
- **Selective `AuthLayer` application.** `AuthLayer` (tower Layer) short-circuits 401 before
  the inner service; `AuthExtractor` reads the injected `AuthenticatedSession` from
  extensions. Applied via a merged sub-router so only `submit-for-processing` is protected —
  `create-session`, `auth/refresh`, `/health`, and the WS upgrade (query-param auth) stay
  public. `refresh` is public by design: the refresh token *is* the credential.
- **Uniform 401 for auth failures.** `submit-for-processing`'s `session_id_mismatch` moved
  from 403 → 401 to match the no-timing-side-channel rule; fallback-ingest does the same.
- **WS in-band refresh never disconnects.** A rejected `auth_refresh` keeps the old token
  active and replies `auth_refresh_error`; rate-limited to 1 attempt/30s/connection. The
  `token_expiring` hint fires once when the token is within 5 min of expiry.
- **fallback-ingest is auth-only in this phase.** Chunk recording/processing is deferred;
  the handler authenticates, cross-checks `session_id`, and acknowledges bytes. Default port
  `3200` (env `PORT`). Not yet in `docker-compose.yml`.
- **E2E `live_auth.rs` (13 scenarios) is docker-gated.** Scenarios 8–9 need fallback-ingest
  run separately (`PORT=3200`). Scenario 11 simulates revocation via a direct Redis `DEL` of
  `refresh_token:{hex}` — there is no public revoke endpoint in the MVP.
- **Reaper flakiness (Phase 14) now also affects auth tests.** New session-creating tests in
  `auth.rs`/`routes.rs` share the global `session:*` namespace; run
  `cargo test -p live-gateway -- --test-threads=1`.
- **Test secrets bumped to ≥32 bytes** (`live-gateway` + integration tests) to satisfy the
  minimum signing-key length.

### Phase 17 — Task 1: fallback-ingest chunk reception + recording

- **Watermark = "next expected seq", NOT "highest contiguous seq".** Deliberate deviation
  from plan 17 prose to match live-gateway's `ChunkHandler` semantics (starts 0; flushing
  seq 0 → 1; ack N = all seq < N durably written). SDK feeds both paths from one queue, so
  the ack contract must be identical. Documented in `recorder.rs` `RecorderInner::next_expected`.
- **EOS flag is inert in fallback-ingest.** No state machine, no finalization — every frame's
  payload writes in seq order regardless of flags. `parse_frame` consumed-bytes count unused
  (single-frame POST body); only the frame is taken.
- **Auth unit tests moved from `main.rs` to `routes.rs` `#[cfg(test)]`** after lib/bin split;
  `fallback_ingest_valid_token` response assertions updated (`accepted`/`received_bytes` →
  `ack`/`watermark`).
- **Lazy file open uses `Option<File>` + `ok_or_else` after the open branch** — avoids
  borrow-checker conflict of `as_mut()` match vs `insert()` while honoring the mandated
  `RecorderInner { file: Option<File> }` shape (no unsafe/unwrap in non-test code).
- **`cargo clean` skipped** — 6 sibling agents (Task 2-7, TS SDK) build in this repo
  concurrently; wiping `target/` mid-flight would break their builds. Run after phase 17
  completes.

### Phase 17 — Task 2 (Client SDK foundation: framing + OPFS store + capture)

- **Task spec overrides plan**: `getUnackedChunks()` takes NO watermark arg (plan's
  `OPFSStore` interface had one). Store reads `highestAckedSequence` from state
  internally. Watermark = "next expected sequence index"; ack `N` ⇒ chunks `0..N-1`
  durable ⇒ unacked iff `seq > highestAckedSequence` where `highestAckedSequence = watermark - 1`.
  Initial `highestAckedSequence = -1`. Contract documented on the `OPFSStore` interface —
  Tasks 3/4/5 must follow it.
- **`FileSystemSyncAccessHandle` types missing from `lib.dom.d.ts`** (TS 5.9): shipped only
  in `lib.webworker.d.ts`. Added `src/opfs-types.d.ts` (global ambient) mirroring the real
  API. Important: handle methods are SYNCHRONOUS by spec (`getSize()`, `write()`, `read()`,
  `close()` return void/number) — only `createSyncAccessHandle()` returns a Promise. Worker
  code must NOT await them. Kept DOM-only tsconfig (no "WebWorker" lib — it conflicts with
  DOM on `self`/`navigator` typings).
- **Module cycle by design**: `opfs-store.ts` ⇄ `idb-store.ts` (factory imports IDB backend;
  IDB backend imports `isStoreState`/`cloneStoreState`/`createInitialStoreState` guards from
  opfs-store). Safe: all cross-references are call-time, nothing at module-eval time.
  Kept guards single-source in `opfs-store.ts` rather than duplicating in worker/IDB.
- **Extra file beyond task list**: `src/idb-store.ts` (Firefox/Safari IDB backend, ~130 LOC).
  Plan acceptance criteria require IDB fallback for non-Chromium; splitting kept
  `opfs-store.ts` under the 250-LOC ceiling. `src/opfs-types.d.ts` likewise new.
- **Worker bundling note for Task 5**: main-thread factory references worker via
  `new URL("./opfs-worker.ts", import.meta.url)` (module worker, `{ type: "module" }`).
  `bun build` needs this pattern handled (asset/entry inlining) or a separate entry point —
  Task 5 owns the build config. Worker is never runtime-imported by the main bundle.
- **bun has no MediaRecorder/MediaStream/indexedDB/SyncAccessHandle**; capture tests install
  a `FakeMediaRecorder` via `Object.defineProperty(globalThis, ...)` (restored in afterEach);
  one test-only `as MediaStream` cast on a stand-in stream (bun lacks MediaStream global).
- **`cargo clean` regret**: ran it before reading the note above — wiped `target/` (1.2GiB)
  while sibling Rust agents may be building. Rust crates rebuild deterministically; leave
  `target/` alone until phase 17 completes.

### Phase 17 — Task 4: Service worker retry tier

- **SW delivery always uses the HTTP fallback path** (`POST /v1/fallback-ingest/{sessionId}/chunks`):
  WebSockets in a background SW are unreliable (worker can die between events). `postChunk`
  is the single transport seam; `flushUnackedChunks` is fully transport-agnostic via `FlushDeps`.
- **`lib.dom.d.ts` lacks the SW-global-scope types**: `ServiceWorkerGlobalScope`,
  `ExtendableEvent`, `SyncEvent`, `ExtendableMessageEvent` live in the `WebWorker` lib, and
  `ServiceWorkerRegistration.sync` / `SyncManager` are absent from `lib.dom.d.ts` entirely.
  tsconfig cannot gain the `WebWorker` lib (DOM/WebWorker conflict on `self`/`navigator`
  typings — see Task 2 notes). Fix: minimal structural interfaces (`SwServiceWorkerScope`,
  `SwExtendableEvent`, `SwSyncEvent`, `SwExtendableMessageEvent` in sw.ts; `SwSyncManager` in
  sw-register.ts) declared locally, with runtime `"sync" in registration` / `instanceof`
  guards before every use. If a future task adds `WebWorker` to tsconfig lib, these local
  interfaces can be deleted in favor of the real types.
- **Session registry design**: `sap-sessions/registry.json` = `[{ sessionId, accessToken,
  fallbackUrl, recording? }]`, written by the main thread (`writeSessionRegistry`, exported
  for Task 5), read by the SW (`readSessionRegistry`). Per-session `state.json` deliberately
  carries no credentials. The `recording` flag lets the SW skip actively-recording sessions.
- **Deviation — no delete on empty sessions**: `flushUnackedChunks` deletes a session only
  when it delivered ≥1 chunk AND zero unacked remain. A session arriving with zero unacked
  chunks is left alone: the main thread may still be recording, and deleting its OPFS
  directory mid-capture loses data. Spec's literal "zero remaining ⇒ deleteSession" would
  race the live recorder (SW sync can fire between chunk captures). Main-thread sync-complete
  lifecycle owns cleanup for that case.
- **SW-context store caveat**: `createStorage()` returns the IndexedDB-backed store inside a
  service worker (SWs cannot spawn the dedicated `Worker` used by the OPFS SyncAccessHandle
  backend). The flush logic is store-agnostic, so a SW-direct OPFS reader (Chromium exposes
  OPFS to SWs) can be plugged in later without touching the flush loop — Task 6 compat
  validation owns that decision.
- **Lifecycle wiring is import-safe and testable**: top-level auto-bind only fires when
  `self instanceof ServiceWorkerGlobalScope` (checked via `globalThis` constructor lookup —
  the bare identifier is undeclared in bun/node). `bindServiceWorkerLifecycle` is exported so
  test 6 exercises install/activate with a mock scope instead of mutating `globalThis.self`
  before import (bun module caching would make that flaky).
- **`unregisterServiceWorker()` takes no scriptURL** (contract fixed by task spec), so it
  matches registrations whose worker `scriptURL` ends with the SDK's default path `/sw.js`.
- **Mocking navigator under bun**: `globalThis.navigator` is configurable; tests swap it via
  `Object.defineProperty` inside `withNavigator`/`withGlobal` helpers that restore the
  original descriptor. `addEventListener` is captured the same way to fire load/online
  handlers deterministically.

## Phase 17 — Fallback Ingest + Client SDK

### fallback-ingest (Task 1)

- **Watermark semantics deviate from the plan prose.** The plan says ack `"watermark": <highest
  contiguous seq>`; implemented as **"next expected sequence index"** (`= highest contiguous seq + 1`,
  starting at 0) to match `live-gateway`'s `ChunkHandler` exactly. This is load-bearing: the SDK feeds
  BOTH paths from one OPFS queue, so `pruneChunks(watermark)` must mean the same thing on the
  WebSocket ack and the HTTP ack. `pruneChunks(N)` → `highestAckedSequence = N-1`, drop `seq < N`.
- **Recording file**: only payload bytes are written (frame headers stripped), in contiguous seq order,
  to `<AUDIO_ROOT>/live/{session_id}/recording.raw` — identical path/layout to live-gateway, so both
  services can share one volume and interleave. `AUDIO_ROOT` env, default `/data/audio` (deployment
  must set it equal to live-gateway's `SAP_SHARED_VOLUME_PATH`).
- **Reordering is in-memory** (`DashMap<SessionId, Arc<SessionRecorder>>` + per-session
  `tokio::sync::Mutex<BTreeMap<u32, Vec<u8>>>`). No Redis, no state machine, no session creation —
  fallback-ingest just receives frames, dedups idempotently (`seq < next_expected || already pending`),
  flushes contiguous runs, and acks. A process restart loses reorder state; acceptable because the SDK
  re-sends undelivered chunks from OPFS.
- **EOS flag is a no-op** for the recording (no finalize/handoff); every frame's payload is written in
  seq order regardless of flags.
- Restructured to lib+bin (`src/lib.rs` exposing `AppState` + `create_router`) mirroring live-gateway;
  `src/recorder.rs`, `src/routes.rs` (+ the 6 auth unit tests moved here), `src/auth.rs` kept.
  `tests/integration.rs` adds 8 tests (valid chunk, out-of-order, idempotent dup, expired 401, session
  mismatch 401, health, gap-hold, multi-session). 16 tests total, clippy `-D warnings` clean.

### Client SDK (Tasks 2–5)

- **Module map** (all under `packages/sap-client-sdk/src/`): `types.ts` (single source of truth for
  shared types + `DeliveryError`), `framing.ts` (`encodeFrame`/`decodeFrame`, `FRAME_HEADER_SIZE=9`,
  `FRAME_AUDIO=0x01`/`FRAME_EOS=0x02`, byte-compatible with `sap-live-core::chunk`), `capture.ts`
  (`AudioCapture` MediaRecorder wrapper + `mimeTypeForCodec`), `opfs-store.ts` (interface + `MemoryStore`
  + `OpfsWorkerStore` proxy + `createStorage()` factory), `opfs-worker.ts` (SyncAccessHandle worker),
  `idb-store.ts` (IndexedDB fallback), `delivery.ts` (`DeliveryManager`), `primary-path.ts`/
  `fallback-path.ts`, `sw.ts`/`sw-register.ts`, `index.ts` (`ReliableAudioRecorder` + re-exports).
- **OPFS on-disk layout contract** (the cross-context invariant the SW relies on): `sap-sessions/{id}/`
  with `chunks.bin` (append-only log of FULL frames, never truncated) + `state.json`
  (`{ highestAckedSequence, deliveryPath, pendingChunks:[{seq,offset,length}] }`). Pruning only rewrites
  `state.json`. The service worker re-reads this same layout (async OPFS API, not the worker proxy).
- **Task 3 agent failed twice** (Sisyphus-Junior over-planned and never emitted the `write` tool calls;
  both background runs produced no files). `delivery.ts`/`primary-path.ts`/`fallback-path.ts` +
  `tests/delivery.test.ts` were written directly by the orchestrator instead. 11 delivery tests.
- **Test seams added to `ReliableAudioRecorderConfig` beyond the plan spec**: `deliveryManagerOptions?`
  (forwarded to the internal `DeliveryManager`, e.g. `stopFlushDeadlineMs` so `stop()` drains in ~50ms
  in tests instead of the 30s default) and `opfsStore?` (inject a `MemoryStore` to inspect durability).
  Both are documented as test/tuning seams; harmless in production.
- **Auth refresh URL**: the recorder derives the HTTP base from the ws `primaryUrl` via
  `replace(/^ws/, "http")` and POSTs `{httpPrimary}/v1/auth/refresh` with `{refresh_token}` on
  `auth_expired`; the returned `access_token` is pushed into both paths via `setAccessToken`.
- **Sync-complete lifecycle**: `onSyncComplete` fires + `unregisterServiceWorker()` when the EOS frame's
  seq is acked. `deleteSession()` is deferred to the END of `stop()` (guarded on the synced flag) —
  calling it from within the ack path raced with the DeliveryManager's still-running `flushLoop`/
  `waitForDrain` and made `MemoryStore` throw "not initialized" mid-stop. `destroy()` deliberately never
  deletes OPFS data (per plan).
- **Store reads are strict**: `MemoryStore.getUnackedChunks`/`getState` throw when not initialized (used
  by the SW test to assert deletion). This is why session deletion had to move out of the ack path.
- **Build**: `bun build src/index.ts --target browser` → `dist/index.js` (10 modules, ~38 KB) and
  `dist/sw.ts` → `dist/sw.js` (~15 KB). Added `exports` map (`.` → dist/index.js, `./sw` → dist/sw.js)
  and `dist/` to `.gitignore` (was previously un-ignored; build output is reproducible).

### Verification status

- Rust: `fallback-ingest` 16 tests green, `clippy -D warnings` clean, `cargo fmt` clean.
  `tests/e2e/live_full_cycle.rs` (5 fallback-ingest E2E scenarios) compiles + clippy clean + fmt clean;
  docker-gated like the other live e2e tests.
- SDK: 39 `bun test` cases green (13 foundation + 6 SW + 11 delivery + 9 API), `tsc --noEmit` clean,
  `oxlint` clean, `bun run build` clean.
- **Environment limits**: only Chromium Playwright binaries are installed (`~/.cache/ms-playwright/
  chromium-1234` + headless shell); no Firefox/WebKit, no Node.js (bun only). Playwright runs via
  `bunx playwright test`. The compat matrix therefore runs Chromium locally; Firefox/WebKit specs are
  written + documented but not runnable here.
- **Pre-existing `cargo fmt` drift** (NOT introduced this phase): `crates/sap-core/src/security.rs`,
  `services/gateway/src/routes.rs`, `services/gateway/tests/integration_test.rs`,
  `tests/e2e/live_handoff.rs` are unformatted under the current rustfmt. Left as-is (out of scope);
  `cargo fmt --check` at the workspace level will report them until a separate fmt pass.

### Client SDK — Task 6 (browser compat matrix) + Task 7 (Playwright half)

- **Playwright browser suite** (`packages/sap-client-sdk/tests/browser/`): 11 Chromium tests, all green.
  `framing.spec.ts` (4: roundtrip/EOS/64KB/truncated), `opfs.spec.ts` (3: append+prune, worker-restart
  durability, deleteSession), `capture.spec.ts` (1: fake stream → OPFS), `delivery.spec.ts` (3: primary
  ack, primary→fallback switchover + HTTP delivery, sync-complete cleanup). Run with
  `bunx playwright test --project=chromium`.
- **Mock server** (`tests/browser/mock-server.ts`) uses `Bun.serve` (fetch + `websocket`). It implements
  the primary WS protocol (`/v1/live-sessions/{id}/stream`, sends `{"type":"ack","watermark":0}` on open,
  acks binary frames with `watermark=seq+1`) and the fallback HTTP protocol
  (`POST /v1/fallback-ingest/{id}/chunks` → `{"ack":true,"watermark":N}`), tracks frames per session in
  memory, and exposes `GET /__chunks/{id}` + `POST /__reset` for server-side assertions. It also builds
  the SDK + worker before serving.
- **Capture approach**: Chromium headless has no mic, so capture uses a fake stream from an `AudioContext`
  oscillator routed into a `MediaStreamAudioDestinationNode` (`fixtures/harness.js`). This is deterministic
  (no device enumeration / permission prompt) and produces real audio the MediaRecorder records.
  `getUserMedia` is stubbed for the recorder lifecycle tests; `--use-fake-device-for-media-stream` /
  `--use-fake-ui-for-media-stream` flags + `microphone` permission are also declared as a fallback.
- **SDK BUG (reported, not patched)**: the main bundle references its OPFS worker via
  `new URL("./opfs-worker.ts", import.meta.url)` (`opfs-store.ts` `createStorage()`), but the package
  `build` script only bundles `src/index.ts` and `src/sw.ts`. `bun run build` therefore emits
  `dist/index.js` + `dist/sw.js` but **no worker**, so `createStorage()` would 404 on the worker in a real
  consumer and silently break OPFS durability. Worked around in the mock server (it builds the worker to
  `dist/opfs-worker.ts` — JS content, `.ts` name, served as `text/javascript`). Fix belongs in the
  package build script, not the test suite.
- **Playwright version pinned to 1.62.1** (not 1.63.0): the installed Chromium binaries are revision
  `1234`, which matches playwright-core 1.62.1; 1.63.0 wants revision `1243` (not installed) and aborts
  with "Executable doesn't exist". `bun add -d @playwright/test@1.62.1`.
- **Missing Chromium system libraries**: the CI image ships the browser binaries but not their runtime
  deps (`libatk`, `libatk-bridge`, `libasound`, `libatspi`, `libcups`, `libcairo`, `libpango`,
  `libXcomposite/damage/fixes/randr`, …). `ldd` on the headless shell showed them absent and the browser
  aborted at load time. No passwordless sudo, so the deps were resolved without root: downloaded the
  Ubuntu `noble` Contents + Packages indexes, mapped each missing `.so` → package, `dpkg -x`-extracted
  the `.deb`s into `/tmp/chromium-deps`, and `playwright.config.ts` prepends those dirs to
  `LD_LIBRARY_PATH` (auto-detected via `SAP_CHROMIUM_LIBS` or `/tmp/chromium-deps`; no-op on hosts with
  system libs). One-off resolver script kept at `/tmp/debdeps/resolve.py` (not in the repo).
- **`--no-sandbox` required**: Ubuntu 24.04 disables unprivileged user namespaces (AppArmor), so the
  headless shell aborts with "No usable sandbox!" unless `--no-sandbox` is passed (added to the chromium
  project's `launchOptions.args`).
- **`bun test` vs `.spec.ts` collision**: bun's default discovery also matches `*.spec.*`, so the four
  Playwright specs would be picked up and crash (`test.describe` is not bun's API). Fixed by scoping the
  package `test` script to `bun test ./tests/*.test.ts` (unit tests only).

### Phase 18 Task 1 — Transcription V2 schema (types + gateway validation)

- **V1 integer `num_speakers` is intentionally dead**: `TranscriptionRequest.num_speakers` is now
  `Option<SpeakerCountRange>` and the legacy `"num_speakers": 3` JSON fails deserialization (no
  alias/untagged tolerance). Callers must send `{"min":..,"max":..}`. V1-minimal payloads that *omit*
  num_speakers/keyterms/language still parse via `#[serde(default)]`.
- **Workspace literal fallout is bigger than the type itself**: every `TranscriptionRequest` **and**
  `Segment` literal in the workspace breaks when the structs grow fields, including in `#[cfg(test)]`
  helpers and integration-test seeds. Fixed all sites repo-wide (`cargo check --workspace --all-targets`
  proves it). `Segment` gained `channel`/`keyterms` behind
  `#[serde(default, skip_serializing_if = "Option::is_none")]` so V1 consumers see them absent.
- **`KeytermEntry::canonical()` rule**: for a `Group`, the canonical output is the **longest** key;
  `max_by_key` ties resolve to the last of the longest. All keys stay matching inputs via
  `variants()`. Empty group → canonical `""`.
- **`ChannelSpeakers` serde**: its three Options carry `#[serde(default)]` but no `skip_serializing_if`,
  so `speaker_source`/`num_speakers`/`speaker_labels` serialize as explicit `null` inside
  `channel_speakers[]` (same convention as the request's other Option fields). Gateway persistence test
  asserts that exact wire shape (incl. `"keys": null` on `find_replace` entries).
- **`bool` defaults need a serde helper**: `replace_labels_in_transcript` defaults `true` via
  `const fn default_true()` (private helper in `sap-core` types.rs); plain `#[serde(default)]` only
  yields `false`.
- **Gateway validation** (all in `create_transcription` before enqueue): range with both bounds absent
  → 400 `num_speakers with no bounds`; `min > max` → 400; unknown `mode` → 400 listing accepted modes
  from `sap_core::types::PREMADE_MODES`. `routes.rs` imports the const via the `types` module path
  (`sap_core::types::PREMADE_MODES`), since sap-core does not glob-re-export `types` at the crate root.
- **Preprocess + escalate fan-out transitional mapping** (deviation from "don't touch worker logic",
  required to keep the workspace compiling): worker handlers read the V2 range off
  `TranscriptionRequest` but the legacy queue messages (`DiarizeMessage`/`SpeakerLabelMessage`) still
  carry `Option<u32>`. A private `speaker_count_hint()` collapses a range to a count **only when
  `min == max`** (exact-fixed range); any genuinely bounded range yields `None` (auto-detect). Preprocess
  also maps grouped keyterms down to canonical strings via `KeytermEntry::canonical()` for the legacy
  `TranscribeMessage`. Tasks 3/7 replace these with full-range/full-entry threading. Worker test seeds
  were switched from integer `num_speakers` to equal-bound `{"min":n,"max":n}` JSON to keep them green.
- **live-gateway/src/handoff.rs touched only at the sap-core literal**: its V1 mirror
  `SubmitForProcessingRequest` is untouched (still `Option<u32>`/`Vec<String>`);
  `to_transcription_request` adapts count → `{min:n,max:n}` fixed range and strings →
  `KeytermEntry::Plain`, and V2-only knobs are left at defaults. Required for `cargo check --workspace`.
- **Gateway integration tests are not parallel-safe**: they share one Redis DB (`FLUSHDB` per server
  start) and the `q:preprocess` stream. Run with `cargo test -p gateway -- --test-threads=1`, else
  `client_disconnect_does_not_cancel_job`/held-connection tests flake against other tests' wipes.
- **Existing repo drift (not introduced here)**: root `Cargo.toml` has an unused `[build]` key warning;
  several pre-existing formatting drifts were left when rustfmt wanted to reflow code untouched by this
  task (e.g. `routes.rs` webhook let-chain, `integration_test.rs` `allow_private_webhook_urls` indent,
  `api_contract.rs` serde_json import ordering).

---

## Phase 18 — Transcription V2

### Wave 1 — Schema, diarization range, candidate names

- **Migration numbering**: plan said `003_candidate_names.sql` but `003_admin_dashboard.sql` existed → new file is `004_candidate_names.sql` (table `speaker_candidate_names(speaker_id, name, position)`, PK `(speaker_id,name)`, `ON DELETE CASCADE`). CI (`.github/workflows/ci.yml`) still applies only migrations 001+002 → in_cluster suites needing 004 (`speakers.rs`, `transcription_v2.rs` scenarios 5/6) would fail in CI until CI applies 004. Update CI when this branch merges.
- **Compose service name vs container_name**: `docker compose exec sap-postgres` fails; service is `postgres`, `sap-postgres` is only the container name. Migrate with `docker compose -f docker/docker-compose.yml exec -T postgres psql -U sap -d sap`.
- **Legacy `X-Num-Speakers` header fully replaced** by `X-Min-Speakers`/`X-Max-Speakers` (each sent only when that bound is `Some`). V1 integer `num_speakers` JSON form intentionally rejected (no untagged tolerance) — schema is a hard V2 break documented in types.rs.
- **SpeakerCountRange gains `Eq`** (T7) so messages/tests can assert equality.
- **sherpa-onnx crates need local native libs to link test binaries**: set `SHERPA_ONNX_LIB_DIR=$HOME/.local/lib/sherpa-onnx/sherpa-onnx-v1.13.4-linux-x64-shared-lib/lib` (also on `LD_LIBRARY_PATH`) or `cargo test -p diarization` (and other sherpa model services) fails with `unable to find library -lsherpa-onnx-c-api`. Pre-existing condition; `cargo check` unaffected.
- **Clustering constraint semantics** (services/diarization/src/clustering.rs): sherpa exposes only single `num_clusters` int (-1=auto). Constrain algorithm = neither→auto; equal bounds→fixed n; else auto pass then ONE re-pass targeting the violated bound (re-run of full `process()`, embeddings not reusable via the Rust binding); failed re-pass falls back to auto result. Pure `resolve_cluster_target` + `cluster_constrained` helpers unit-tested.
- **enroll_speaker signature**: candidate_names appended after display_name, batched insert via `unnest($2::text[]) WITH ORDINALITY` (1-based ord → `ord - 1` for 0-based position).
- **Parallel-agent hazard (orchestration note)**: two background implementers sharing one working tree — one later ran a `git checkout`-style clean that silently reverted the other's uncommitted files (migration + speakers.rs survived, `in_cluster.rs`/`enrollment.rs` reverted). Wave gates must re-verify after parallel waves; prefer single-writer or commit-after-each-task.

### Wave 2 — Transcribe prompt/keyterms + multi-channel

- **TranscribeMessage** now carries `prompt: Option<String>` + `keyterms: Option<Vec<KeytermEntry>>` (sap-core type; dropped `Eq` derive since KeytermEntry has none). preprocess fan-out copies request fields verbatim.
- **asr_primary prompt item** is a sibling `{type:"text", text:...}` content item after the "Transcribe the audio." instruction, truncated to `MAX_PROMPT_CHARS = 512` (chars, multibyte-safe). Never merged into the keyterm guidance sentence.
- **Keyterm group expansion**: `expand_keyterms` in transcribe-worker flattens `KeytermEntry` → canonical (longest) first then other variants, dedup, empty→None. sap-model keeps `Option<&[String]>` (no sap-core dep in sap-model — deliberate).
- **KeytermEntry::canonical** = longest variant (ties: last-of-longest via max_by_key); Group `value` semantics documented.
- **Multi-channel data flow**: preprocess splits >1 ch into `{volume}/{job_id}/channels/ch_{i}.wav`; `DiarizeMessage.channels: Option<Vec<DiarizeChannel{audio_path, num_speakers}>>`; diarize-worker runs N independent calls and rewrites cluster ids to `ch{i}_{orig}` + tags turns `channel: Some(i)`; single-channel path byte-identical (channel omitted when None). `channel_speakers` only honored for genuinely multi-channel input (mono ignores it).
- **`SpeakerLabelMessage` also carries `speaker_labels` + `channel_speakers` + `replace_labels_in_transcript`** (escalate threads request fields). Old queue payloads parse via serde defaults.
- **Merge determinism (align-merge)**: turns sorted by `(channel, start)`; a transcript is consumed by exactly one turn (pass-1 containment first-wins), no double assignment across overlapping channel turns.
- **speaker_labels override keyed by enrolled `user_id`** (not cluster_id — cluster ids are `ch{i}_` namespaced and caller never knows them). PRD example `{"userid_1": "Clinician"}`. Per-channel maps via ChannelSpeakers; uncovered channels fall back top-level → "none". Override applied to `SpeakerMatchRecord.label` too.
- **Mode bundles resolved in finalize (post-ASR)**: consequence — a `mode`'s prompt/keyterms never reach asr-primary context biasing (mode merge happens after transcription). Only find/replace + keyterm annotation effects of a mode are observable downstream. Documented deviation; callers wanting ASR biasing should supply request-level prompt/keyterms.

### Wave 3/4 — find/replace engine, name replace, modes, annotation, filler

- **`sap_core::text` span engine** (shared by find/replace, keyterm annotation, name replacement): `Rule{canonical, patterns, replacement, report_value}`, `process(text, rules) -> (String, Vec<SpanMatch>)`. Case-insensitive Unicode fold, longest-match at each position, leftmost scan, non-overlapping (later overlaps skipped), char offsets into INPUT text, `replaced` = rewrite applied, confidence fixed 1.0. `report_value` lets annotate-only rules report the expansion while leaving text unchanged.
- **find/replace matches** stored into `segment.keyterms` with pre-rewrite offsets; **annotate.rs `Edit` remap** converts every match offset to FINAL published-text coordinates after find/replace rewrites (replaced match end = start + chars(replacement)) then filler deletions (deletion inside a match shrinks end). Tests prove final offsets index the right substrings.
- **In-transcript name replacement** (speaker-label): candidate names → resolved label via engine rules; fold-identical name owned by two differently-labeled speakers → rules dropped (ambiguous); identity replacements skipped; only `segment.text` touched (`keyterms` untouched by this pass). Feature is in_cluster-only (external tiers have no name data) but override map application is tier-uniform.
- **`replace_labels_in_transcript` default true** via `#[serde(default = "default_true")]` on both TranscriptionRequest and SpeakerLabelMessage.
- **filler lists** (filler.rs): en/eng, zh/cmn, hi, ko, es/spa, fr/fra + `CROSS_LINGUAL_DEFAULT = &[]` (unlisted languages = no filtering, conservative). Standalone-word removal only (never substrings like "umbrella"); removes token + one adjacent whitespace run; punctuation kept.
- **Offset remap utility lives in finalize annotate.rs** (no cross-crate need → sap_core::text untouched by later tasks).
- **Orchestration** extracted to `services/finalize-worker/src/postprocess.rs` so handler.rs stays ~190 pure LOC. No-mode/all-defaults/malformed request_json → fast skip, segments byte-identical to pre-V2.

### Wave 5 — e2e suite + gate

- **transcription_v2.rs** = Era-1 style (in-process workers + gateway + wiremock), self-contained spawn helpers with consumer suffix `-v2e2`. Scenarios 5/6 need a REAL PgPool + MockEmbeddingExtractor through the speaker-label stage — local spawner accepts `Option<sqlx::PgPool>`; deterministic in-cluster matching trick: enroll audio byte-identical to the centroid slice (cosine 1.0); stereo split trick for scenario 6 documented in the test.
- **No committed stereo fixture** — synthesized 2-channel 16-bit PCM WAV in-test (interleaved frame-major) matching `sap_audio::read_channels` deinterleave.
- **Workspace test determinism**: Redis-stream test binaries interfere when run with default intra-binary parallelism or across suites → canonical green gate is `cargo test --workspace -- --test-threads=1` (exit 0 verified). Plain `cargo test --workspace` flakes on align-merge idempotency under load (pre-existing pattern, see earlier phases).
- **Commit granularity deviations** (plan wanted 11 atomic commits): T7+T8 (shared tests/e2e/speakers.rs) and T5+T6+T11 (shared lib.rs + postprocess wiring) each landed as one combined commit because file-level splitting would leave red intermediate commits.
- **Pre-existing base drift, not from this phase**: `cargo fmt --check` still flags `security.rs` + `tests/e2e/live_handoff.rs` + `tests/integration/*`; `cargo clippy --workspace --all-targets` flags asr-secondary smoke (spawned process not wait()ed + collapsible if). CI-style `cargo clippy --workspace` (default targets) is clean.

### Phase 19 — Live multi-stream / multi-channel sessions

- **Chunk framing V2 (`sap-live-core::chunk`)**: `FLAG_HAS_CHANNEL = 0x04`. When set, exactly one `channel_index: u8` byte follows `flags` (header = 10 bytes); `payload_length` still counts payload only. V1 frames (flag unset) parse as channel `0` byte-identically. `reorder_chunks` now groups by channel (ascending) and never interleaves; new `reorder_channel(chunks, channel)` for single-track use.
- **`LiveEvent` schema**: `stream_id` + `channel` added to `TurnStart`/`PartialText`/`FinalText`/`TurnEnd`/`Correction`/`Ack`; `stream_id` only on `AuthRefresh`, and new connection-scoped `StreamAck { stream_id, watermark }`. All new fields `#[serde(default)]` so V1-shaped JSON deserializes. Model services (`asr-live-fast-en`, `asr-live-fallback`) emit empty `stream_id`/`channel`; the gateway **re-attributes** every relayed model text event in `turn_pipeline::attribute_text`.
- **Connections**: `ConnectionSet` reshaped to `HashMap<SessionId, HashMap<StreamId, Sender>>`. On accept the server assigns a per-session monotonic `stream_id` (string from "0"), sends `stream_ack`, and acks are routed only to the owning stream; turn/text/correction events broadcast to every stream of the session (tagged).
- **Recording layout changed** to `<root>/live/{session}/{stream}/{channel}.raw` plus `<root>/live/{session}/manifest.json`. `SessionRecorder::finalize_session` writes the manifest from `SessionTimeline` offsets and `session_size` sums the session dir (replaces `recording_size`). Reaper deletes the whole session dir (covers tracks + manifest).
- **Cross-stream alignment**: server receive-time anchoring (`timeline::SessionTimeline`); `live.time_alignment` accepts `receive_time` (default) or `client_timestamp`. The frame format carries no client timestamp, so `client_timestamp` currently degrades to receive-time — kept as a config seam. Residual risk: offset drift under asymmetric network jitter.
- **Handoff**: `ensure_wav` now prefers the manifest and builds ONE combined N-channel WAV (tracks interleaved frame-major, aligned by `start_offset_seconds`, shorter tracks zero-padded) for Phase 18 §13.3 multi-channel diarization; if no manifest it falls back to legacy `recording.raw` → mono WAV, so Phase 14 unit tests are unchanged. Job records gain `manifest_path` when the manifest exists. No async `TranscriptionRequest` schema change was needed.
- **Correction worker (Phase 15 no-regression)**: `TurnMessage`/`CorrectionMessage`/`TurnRecord`/`TriggeredWindow` now carry `stream_id`+`channel`; correction triggers + locks are keyed per track `{session}:{stream}:{channel}`; track path `live/{session}/{stream}/{channel}.raw`. Single-track behavior preserved; per-turn corrections remain provisional per the live addendum.
- **Verification**: `cargo test --workspace -- --test-threads=1` is green with `SHERPA_ONNX_LIB_DIR=$HOME/.local/lib/sherpa-onnx/sherpa-onnx-v1.13.4-linux-x64-shared-lib/lib` (and same on `LD_LIBRARY_PATH`). Without it the sherpa model-service test binaries cannot link.
- **Known limitations (documented, not regressions)**: (1) the Phase 17 HTTP `fallback-ingest` path still reorders per session/channel-0 only — multi-channel durable fallback is a follow-up; (2) a reconnecting SDK WebSocket gets a NEW `stream_id` (PRD §4.4 forbids client-chosen ids / primary-stream special-casing), so replayed chunks land in a new track while the PRD's dropped-connection-identity open question remains open; (3) `run_turn`'s end-of-stream drain broadcasts only `FinalText` (pre-existing), dropping any interim partials at turn end.
- **Test coverage**: in-process `services/live-gateway/tests/multi_stream.rs` (7 scenarios, run locally, green) + docker-gated `tests/e2e/multi_stream.rs` (6 plan scenarios, compile-verified).

### Phase 19 — Client SDK channel framing (T2)

- **`framing.ts` V2 (Rust-byte-compatible)**: `FRAME_HAS_CHANNEL = 0x04`; `encodeFrame(seq, payload, flags, channelIndex=0)` sets the flag + a `channel_index` byte at offset 9 only when `channelIndex > 0`; channel 0 writes the V1 9-byte header byte-identically. `decodeFrame` reads the channel conditionally and returns `channelIndex` (0 for V1). `FRAME_HEADER_SIZE_WITH_CHANNEL = 10`.
- **`capture.ts`**: `AudioCapture` gains `channelIndex`; new `splitChannels(stream, n)` (AudioContext + ChannelSplitterNode + per-channel `MediaStreamAudioDestinationNode`) and `MultiChannelAudioCapture` (one recorder per channel, `onChunk(blob, channelIndex)`). Graceful mono degradation to `[stream]` when AudioContext/channel count is unavailable.
- **Durable store is channel-aware without changing V1 behavior**: `frameKey(channel, seq) = channel * 2^32 + seq` (channel 0 → `seq`), `PendingChunk.key/channel`, per-channel watermarks (`highestAckedByChannel`; channel 0 stays in `highestAckedSequence`). `appendChunk(frame, key?)` and `pruneChunks(watermark, channel?)` default to the V1 channel-0 semantics. Delivery/primary/fallback/service-worker thread the ack `channel` (`{"type":"ack","channel":N,...}`) through.
- **`ReliableAudioRecorder`**: `channels?: number` config (default 1). >1 splits the capture stream, uses per-channel sequence indices starting at 0, sends a per-channel EOS on `stop()`, and fires `onSyncComplete` only once every channel's EOS is acked. `onChunkQueued`/`onChunkAcked` gain an optional channel arg.
- **Limitation**: the Phase 17 HTTP `fallback-ingest` ack is a single watermark with no `channel`, so the SDK treats fallback acks as channel 0; multi-channel durable delivery over the fallback path is not supported server-side (documented, out of plan-19 scope).
- **Process note**: the delegated SDK subagent exceeded its tool-call limit and was cancelled; the orchestrator completed `index.ts` wiring (multi-channel capture + per-channel EOS/sync) and added the channel framing tests in `tests/framing.test.ts`.

## Phase 20 — TTS Streaming Service

### Architecture / contract decisions

- **Standalone 202 + stream resolution**: the PRD's `-> 202 { "tts_request_id" }` followed by streamed audio cannot be one HTTP response. Resolved as: standalone returns `202 Accepted`, `Content-Type: audio/wav`, header `x-tts-request-id: <uuid>`, and the audio as the chunked body. The id arrives in the status line/headers before the body completes. Conversation-attached returns `202 application/json` `{"tts_request_id": ...}` and delivers audio out-of-band. Documented in `routes.rs`; e2e asserts the header.
- **Conversation client-stream contract is Phase 21 and does not exist yet.** `live-gateway`'s `ConnectionSet` is `Arc<RwLock<HashMap<SessionId, HashMap<StreamId, mpsc::UnboundedSender<LiveEvent>>>>>` — JSON-only; there is **no outbound binary path** on the live client socket (binary is inbound client-audio only). `services/voice-agent-gateway` does not exist. So `tts-gateway/src/conversation.rs` implements an abstract `ClientStreamSink` + `ClientFrame::{Json, AgentAudio}` and a concrete `RedisConversationSink` that `PUBLISH`es raw bytes to `conversation:{conversation_id}:agent_audio`. Unit-tested in isolation (order preservation, interleaving with a JSON frame, mid-stream cancel). **Phase 21 must subscribe to that channel and write `Message::Binary`, or widen `ConnectionSet` to carry a binary variant.**
- **No agent-audio frame envelope.** PRD only mandates binary-vs-JSON discrimination, so agent audio is raw bytes; the transport (WS opcode Binary/Text) is the discriminator. If Phase 21 needs flags/markers, add them there.
- **Hard error, no third tier**: uncovered language → 400 `"language not supported by either configured model"` before any upstream call (asserted by e2e: neither mock hit).

### Detection / routing / voices

- **Text LID is a self-contained classifier** (Unicode script ranges + per-language Latin stopword scoring) in `lid.rs` — no new crate, offline-safe, deterministic. Placeholder-quality: replace with a real text-LID model when selected; tests pin the clear cases. `normalize_language` preserves finetune tags (`pt-br`, `es-es`, `pt-pt`, `zh-cmn`, `es-mx-latam`) and strips other region subtags (`en-US`→`en`).
- **Qwen3-TTS coverage set is a documented placeholder**: `PRIMARY_LANGUAGES = [en, zh, ja, ko, de, fr, ru, pt, es, it]`. Confirm against the actual Qwen3-TTS CustomVoice language list before relying on it. Chatterbox set is taken from PRD §4.2.
- **Voice catalog is a 3-id placeholder** (`agent-default/warm/calm`), config-driven via figment `Toml::string`/`Toml::file`. Real catalog content remains the PRD §8 open question. `VoiceCatalog::load` falls back to `placeholder()` when the file is absent, so the gateway runs without a mount.
- **Voice-cloning guard = `#[serde(deny_unknown_fields)]`** on `TtsStreamRequest` (Rust) and `model_config = ConfigDict(extra="forbid")` (Python). Any unknown field, notably `reference_audio`, is rejected at the boundary (4xx/422) before any model call — verified in gateway unit tests, e2e, and per-service smoke tests.

### Model services (Python)

- **Weights are volume-mounted, not baked**, despite `plans/02`/`plans/20` saying "baked into images" — the Dockerfile does not COPY weights (matches the actual `asr-primary` mechanism; flagged as pre-existing doc drift).
- **`response_format=opus`**: `tts-primary` rejects it with 400 (no encoder in the honest path); `tts-fallback` accepts `ogg` for interface parity but still emits a WAV container. Codec work is outstanding. The gateway always requests `wav`.
- **`tts-fallback.checkpoint_for()`** (finetune preference, PRD §4.2) is implemented and unit-tested but **not yet wired into `load_model`/`synthesize`** — the Chatterbox engine adapter is a placeholder; the language/checkpoint selection seam is ready.
- **Python smoke tests were not executed locally**: host Python has no `fastapi`/`pytest` and the environment is offline, so they were validated by `py_compile`/`ast.parse` only. The subagent additionally ran the pure functions (`checkpoint_for`, `wav_header`, `_normalize_language`) against the real source with stubbed fastapi/pydantic modules. Run `pytest services/tts-primary/tests services/tts-fallback/tests` once deps are available.

### Infra

- **Workspace excludes**: `services/tts-primary` and `services/tts-fallback` are Python directories and must stay in root `Cargo.toml` `exclude` or the `services/*` glob breaks `cargo`. `services/tts-gateway` auto-includes.
- **Ports**: tts-primary host 8010→8000 (GPU), tts-fallback host 8011→8000 (CPU), tts-gateway 3120. Swarm: primary pinned `node.labels.gpu == true` with `generic_resources: NVIDIA-GPU`; gateway mounts external config `sap_voices` (create with `docker config create sap_voices docker/config/voices.toml` before `stack deploy`).
- `Cargo.lock` only gained `tts-gateway` (no new external crates: `figment`, `async-trait`, `reqwest`, `futures-util`, `wiremock` were already in the lock).

### Verification

- `cargo test --workspace -- --test-threads=1` (with `SHERPA_ONNX_LIB_DIR` + `LD_LIBRARY_PATH`) = **781 passed / 0 failed**, including new `tts-gateway` (36 tests) and `tests/e2e/tts.rs` (6 passed, 1 ignored for Phase 21).
- `cargo clippy --workspace -- -D warnings` clean; `cargo clippy -p e2e-passthrough --test tts -- -D warnings` clean.
- `cargo fmt --all -- --check` flags only pre-existing drift (`crates/sap-core/src/security.rs`, `tests/e2e/live_handoff.rs`, `tests/integration/*`); no Phase 20 file is unformatted.
- `docker compose config` + `docker stack config` validate.
- **Commit granularity deviation**: the plan listed separate LID/voices/route/delivery/cancel commits, but `tts-gateway` is one interlinked lib crate (every module is referenced from `lib.rs`/`routes.rs`), so splitting would leave non-compiling intermediates. Landed as one `feat(tts-gateway)` commit instead.

---

## Phase 21 — Voice Agent / Conversational Mode

### Architecture — wrapping live, not rebuilding

- **`voice-agent-gateway` wraps one live session by acting as an additional WebSocket client of `live-gateway`.** On `POST /v1/conversations` it calls `live-gateway`'s `POST /v1/live-sessions`, stores the returned `session_id` + live `access_token`, then the bridge connects to `ws://live-gateway/v1/live-sessions/{id}/stream?access_token=...`. Because `live-gateway` broadcasts every `LiveEvent` to *all* senders registered for the session (`ConnectionSet`), this single connection receives `turn_start` / `partial_text` / `final_text` / `turn_end` / `correction` for the conversation's audio — **no change to `live-gateway` was required.**
- **Client audio is forwarded verbatim as binary `ChunkFrame`s.** The voice-agent client-stream accepts the same framing as the live client-stream and passes bytes through unchanged, so framing/channel semantics stay owned by `sap-live-core::chunk`. The bridge separately parses the same bytes for local VAD (barge-in).
- **Partials are only reachable this way.** There is no Redis tap for `partial_text`/`final_text` (only finalized turns publish to `session:{id}:turns`), so wake matching depends on the bridge's live WS connection rather than a Redis subscription.

### Turn-taking (T3)

- **Reuse, not a new detector.** The `turn_end` forwarded to the admin stream is the live `LiveEvent::TurnEnd`, which `live-gateway` generates from its own VAD (`TurnDetector`, 800 ms silence default). The fallback ASR model's own `TurnEnd` is dropped by `attribute_text`, so there is exactly one turn_end source. No new detection mechanism was added.

### Wake-phrase detection (T2)

- **Fuzzy match is a sliding-window Levenshtein over the normalized text.** Tolerance is a fraction of phrase length (`allowed = ceil(tolerance * phrase_len)`, clamped), matching if the best window distance ≤ `allowed` with `allowed < phrase_len`. Tolerance `0.0` degrades to exact containment, so it is a strictness knob rather than a boolean.
- **Compute-for-customizability tradeoff accepted (PRD §4.1/§8):** matching runs over the *fast-tier ASR transcript* already produced for normal turns, so an admin can enter arbitrary phrases with zero training. Cost is continuous ASR during `listening_for_wake` and dependence on the turn routing (a fallback-routed turn still yields text). A dedicated keyword-spotter would be cheaper but cannot be zero-shot — this was a deliberate, flagged tradeoff.
- During `listening_for_wake` the bridge **suppresses all transcript forwarding** (client + admin) and only reacts to a match, per PRD §4.2.

### Barge-in (T5) — deviation: agent-audio correlation gap

- **Phase 20's agent-audio Redis contract has no `tts_request_id`.** `tts-gateway`'s `RedisConversationSink` publishes raw audio bytes to `conversation:{id}:agent_audio` with no envelope and no stream id (documented in Phase 20 discoveries). That is sufficient to *detect* playback but not to know *which* TTS request to cancel.
- **Added two additive admin commands to close the gap:** `{"type":"agent_audio_started","tts_request_id":"..."}` and `{"type":"agent_audio_ended"}`. The external admin server announces the in-flight TTS request; the bridge records it so `barge_in.auto_cancel=true` can call `POST /v1/tts/stream/{id}/cancel`. The PRD's documented commands (`stop_conversation`, `cancel_agent_audio`) are unchanged; this is a strict superset. Without `agent_audio_started`, barge-in still fires but auto-cancel is skipped (logged).
- **Playback-active is inferred, not signalled.** `agent_audio_active` is set by `agent_audio_started` (or the first audio payload) and cleared after a 1000 ms no-audio tail or `agent_audio_ended`, because the Redis channel has no end marker. A false-positive barge-in during the tail calls cancel, which returns 404 if the request already ended — treated as a no-op.
- **Barge-in VAD is the normal earshot detector on forwarded PCM**, interpreting a speech-onset edge during playback as an interruption — the same always-running detection, per PRD §5. `barge_in` is emitted to the admin stream immediately on onset (not at turn end) and is **admin-only** on the wire.
- **`tts-gateway` cancellation is in-process only** (`CancellationRegistry`, a `watch` map — not Redis-backed). Auto-cancel therefore only works when the cancel POST lands on the same replica that accepted the TTS stream. Swarm currently runs `tts-gateway` at `replicas: 1`; **scaling it will silently break barge-in cancellation** (404 while audio keeps playing). Flagged for a future Redis-backed cancellation registry.

### End-of-thought (T6)

- **Elapsed-since-`turn_end` heuristic, fired once per silence period.** `TurnStart` resets the timer; `TurnEnd` starts it; a tick fires `Signal`/`AutoStop` once after the configurable threshold. Default `signal_only` (PRD §7); `auto_stop` transitions to `stopped`. The semantic-transcript upgrade remains future work as specified.

### State + persistence

- **Conversation state lives in Redis at `conversation:{id}`** (hash field `record` = JSON). `listening_for_wake → conversation_active → stopped`; `stopped` is terminal. Empty `wake_phrases` skips straight to `conversation_active`. Stopping does **not** delete or mutate the underlying `session:{id}` — `stopped` only gates conversation processing; the live session closes normally when the bridge drops its stream and remains submittable.
- **Conversation-scoped tokens are minted on a `SessionId` wrapping the conversation UUID** via the existing `sap-auth` `mint_tokens`; the wrapped live session's token is kept server-side in the conversation record so the bridge can authenticate to `live-gateway`. In-band `auth_refresh` and `POST /v1/auth/refresh` are reused unchanged.

### Testing

- **E2E harness uses a scripted mock `live-gateway`, not the real one.** An in-process axum mock serves create/stream/submit and forwards test-driven `LiveEvent`s from an `mpsc` channel, so wake/dual-delivery/barge-in/end-of-thought are deterministic and need neither GPU models nor the real VAD. Real Redis (`127.0.0.1:6379`) is the only infrastructure dependency.
- **Verification:** `cargo test -p voice-agent-gateway` = **63 passed**; `cargo test --test voice_agent -- --test-threads=1` = **8 passed** (one per PRD scenario); clippy `-D warnings` + fmt clean on the new crate and e2e target.

### Conventions / deviations

- **No `[lints]` section added** — no crate in the repo opts into `[workspace.lints]` (`workspace = true`), so adding it would make the new crate the only pedantic/nursery-enforced member. Matched existing convention; the workspace lints at the root remain declared-but-not-inherited (pre-existing repo-wide gap).
- **Commit granularity deviation:** the plan listed 8 atomic per-task commits, but `lib.rs` couples every module, so per-file commits would produce non-compiling intermediates. Landed as a small number of buildable commits (service, e2e, discoveries) rather than 8 broken ones — same rationale as Phase 20.
- **Compose/Swarm wiring and API reference docs are intentionally deferred** to Phase 22 (`22-docs-update.md`), which owns the docs pass; plan 21's acceptance criteria do not include deployment wiring.

---

## Phase 22 — Documentation Update

### Scope / approach

- Docs were rewritten against **implemented code**, not plan intent. Ground truth was collected with 5 parallel exploration passes (async V2 schema, live routes/events, TTS, voice agent, services/config/docker) before any prose was written; each doc-writing task then re-verified names in source. `mode`-not-enum, `speaker_labels` keyed by `user_id`, the 10-byte chunk frame, `keyterms` (not `keyterm_hits`), and the non-rotating refresh token were all confirmed in source.

### Doc-vs-behavior deviations recorded (not silently "fixed")

- **Premade `mode` is a validated string, not an enum.** `crates/sap-core/src/types.rs` holds `mode: Option<String>` checked against `PREMADE_MODES = ["pharmaceutical", "legal"]` at the gateway. Mode bundles are embedded static data in `finalize-worker/src/modes.rs`, not TOML files as the plan allowed.
- **Keyterm/find-replace matching is literal case-insensitive only; `confidence` is always 1.0.** No fuzzy scoring exists despite plan wording.
- **In-transcript name replacement never emits `keyterms`** — it only rewrites `Segment.text` (`speaker-label-worker/src/name_replace.rs`).
- **Multi-channel is never forced by the presence of `channel_speakers`** — it triggers only when the uploaded WAV is genuinely multi-channel (`preprocess-worker/src/handler.rs`).
- **`speaker_labels` override map is keyed by enrollment `user_id`,** not the UUID `speaker_id` the plan's Task 9 described.
- **Correction lock key is per-track.** The plan's Task 8 text said `correction:{session}:lock`, but `live-correction-worker/src/main.rs` passes the track key into `acquire_lock`, so the real key is `correction:{session}:{stream}:{channel}:lock`. (The lock helper's parameter is misnamed `session_id`.) Runbook documents the source-verified form and flags the discrepancy.

### Deployment gaps flagged (documented, not wired)

- `docker-stack.yml` lacks `live-gateway`; neither compose nor stack includes `voice-agent-gateway`, `live-correction-worker`, or `fallback-ingest`, and those three have **no Dockerfile**. Docs mark them as implemented-but-unwired.
- `docker/docker-compose.yml` maps host **8090 for both `dlq-worker` and `live-gateway`** (a port collision), documented as an operational gotcha in `docs/runbook.md` and `docs/deployment.md`.
- `live.time_alignment` config exists but is a seam: alignment is always receive-time, and `client_timestamp` degrades to it because the frame carries no client timestamp.
- TTS notes carried forward: `tts-fallback` `checkpoint_for` is unwired; `tts-gateway` `shared_volume_path` is unused; cancellation is in-process only (keep `tts-gateway` at 1 replica until a Redis-backed registry exists); voice-agent `stopped` can be broadcast twice; voice-agent barge-in auto-cancel requires the admin `agent_audio_started` announcement to learn the in-flight `tts_request_id`.

### Verification

- Final tree: README + 13 docs under `docs/` (3 new: `transcription-v2.md`, `tts.md`, `voice-agent.md`; `live-architecture.md`/`live-api.md` fully rewritten off the Phase 11 stubs).
- Cross-reference check across `README.md` + `docs/*.md` including `../prds/` and `../plans/` links: **no dangling links**.
- Docs-only change; no Rust/TS source touched, so `cargo clean` was a no-op and no build/test re-run was required.

### Unified platform foundation — Postgres work queue and audio store

- New target documents live in `docs/specs/`; they are the source of truth for the restructuring, not the old phase plans.
- Work claiming uses one SQL transaction with `FOR UPDATE SKIP LOCKED`; expired leases are immediately reclaimable and completion/failure require the lease owner, fencing token, and an unexpired lease.
- Expired work that already exhausted its attempts is marked failed during a later claim attempt. This lazy reaping avoids a separate scheduler process.
- Store tests require Postgres via `TEST_DATABASE_URL` (default `postgres://sap:sap@localhost:5432/sap_test`) and serialize against a shared test database.
- `sap-audio-store` writes via a sibling temporary file and atomic rename. It deliberately has no S3 implementation yet; the trait is the boundary.
- Existing formatting debt elsewhere in the workspace fails `cargo fmt --all -- --check`; format only touched packages until old code is removed.

### Unified platform foundation — roles and first transcription slice

- `services/sap` is the new role-based binary. `api` and `worker` can run together or separately; local audio is the default destination and the sherpa-onnx secondary ASR HTTP service is the first transcriber.
- Worker claim execution renews leases while the handler runs and stops recording an outcome if renewal loses ownership. Handler failures become retryable attempts, not worker crashes.
- The first slice reads the complete audio object into memory before calling the existing ASR service. Streaming model input and ranged processing remain required before large-file production use.
- `sap-audio-store` has an S3-compatible implementation behind its default-off `s3` feature. The new server does not wire named destination configuration yet.

### Unified platform — named audio destinations

- `sap-server` now loads optional TOML configuration (`SAP_CONFIG`) and builds a named audio-store registry; environment variables retain precedence for common server settings.
- Uploads select a destination with `POST /v1/audio?destination=...`, defaulting to the configured default. Audio metadata stores the name, and workers resolve it from their own registry.
- S3 support is enabled in the server build but no live S3 endpoint has been exercised; constructor and key-validation tests only.
- Credentials are direct config values for now; external secret references are deferred.

### Unified platform — sessions and client drafts

- Sessions and their chunks/drafts live in Postgres; chunk bytes live under the session prefix in the session's audio destination so another API process can continue.
- Draft submission is rejected unless the session explicitly selects `draft_mode = "client"`. Text length and range ordering are validated before insert.
- Axum 0.7 route parameters use `:name`, not `{name}`. The new routes use `:job_id` and `:session_id`.
- Session audio assembly, sequence-gap checks, and scheduling the final pass are not implemented yet; the WebSocket currently stores accepted input and closes the session.

### Unified platform — session assembly and S3 test environment

- `docker/platform-compose.yml` provides the new platform's Postgres and SeaweedFS services. SeaweedFS is pinned to `4.59`; its `mini` mode accepts `S3_BUCKET`, `AWS_ACCESS_KEY_ID`, and `AWS_SECRET_ACCESS_KEY` directly and creates the bucket on startup.
- The S3 integration test covers both a small PUT and a 9 MiB multipart upload against SeaweedFS. It skips without `TEST_S3_ENDPOINT` unless `REQUIRE_S3_TESTS=1` is set.
- Closing a session with chunks creates one job whose assembly work transitions to transcription inside the same job. `WorkHandler` can return `Committed` when it has atomically recorded completion and successor work, so the worker runtime does not complete the lease a second time.
- Assembly currently rejects multiple `(stream_id, channel_index)` combinations and requires contiguous sequences from zero. Multi-stream assembly remains future work.

### Unified platform — optional diarization stage

- `sap-processing` now supports an optional diarizer after transcription. It calls the existing `/diarize` HTTP service and assigns speakers to words by maximum time overlap, splitting an utterance when the speaker changes.
- Diarization is configured per worker with `SAP_DIARIZATION_URL` or `worker.diarization_url`; without it, results remain speakerless.
- Diarization failure fails the transcription attempt and follows normal job retry. The service currently requires WAV input, so encoded session formats still need decoding/preprocessing before production use.

### Unified platform — speaker snippet API

- Speaker samples retain audio in the configured destination and store embeddings as a `double precision[]` in Postgres for now; no pgvector matching is wired yet.
- The API calls a new `POST /embed` service contract configured by `SAP_EMBEDDING_URL` / `embedding.url`. No model service implements that endpoint yet, so sample creation returns 503 without one.
- Sample uploads are bounded to 10 MiB and held in memory for embedding; this is intended for short snippets, not long recordings.
- Snippet deletion removes database records first and then attempts blob deletion; an orphaned object can remain if blob deletion fails.

### Unified platform — speaker embedding endpoint and snippet matching

- The diarization model service now exposes `POST /embed`, returning a 3D-Speaker embedding for WAV audio. It constructs a fresh extractor per request, matching the existing diarization pattern because the sherpa extractor is not safe to share across concurrent calls.
- Async transcription workers now optionally match diarization speakers against snippet candidate centroids. Cluster audio is sliced from WAV utterance intervals, embedded, and compared by cosine similarity with a fixed `0.7` threshold; matches fill `external_id` and display name.
- Matching is WAV-only and async-only for now. It does not learn or update snippets from accepted matches.
- The diarization migration test binary still requires the native sherpa-onnx/onnxruntime libraries at link time in this environment; library/bin checks pass, but its tests were not executed here.

### Unified platform — canonical transcript records

- Transcripts now live in a `transcripts` table instead of only inside a work item's result JSON. Work results reference the transcript id; job reads return the latest final transcript content.
- A partial unique index enforces one final transcript per job. Replacing it marks the prior final row superseded in the same transaction.
- The schema permits session-scoped and provisional transcripts, but live provisional writes and replacement by the session's final job are still unimplemented.

### Unified platform — session final transcript retrieval

- `GET /v1/sessions/{id}/transcript` returns the latest final transcript joined through the session's job, or null while it is unavailable.
- `GET /v1/sessions/{id}` now exposes `final_job_id`; WebSocket close replies with the scheduled job id.
- The assembly worker test now runs assembly, transcription, and session transcript retrieval end to end with a mock ASR service.

### Unified platform — provisional live transcripts

- Server-mode sessions now publish provisional transcripts over the WebSocket and persist them in Postgres. Client-draft sessions skip server live ASR.
- Encoded accumulated audio is decoded through the `ffmpeg` binary to 16 kHz mono WAV before live ASR. Reconnects reconstruct the accumulated audio from stored chunks.
- Live updates are throttled to one publish per second per connection, but still retranscribe all accumulated audio; this is a correctness-first implementation with a known O(n²) cost for long sessions.
- Final transcript publication marks the session's provisional transcripts superseded. Draft annotations remain unused by final processing and are still not validated against decoded duration.

### Unified platform — streaming TTS in the API role

- TTS now uses the common API process with primary/fallback upstream URLs, language detection, and Postgres-backed cancellation checked per forwarded audio chunk.
- Voice ids currently pass through to whichever tier handles the request; mapped preset catalogs are not implemented.
- Fallback is only attempted on failure to open the upstream stream; a mid-stream failure is not retried.

### Unified platform — conversations, multi-stream assembly, retention, legacy removal

- Conversations now persist active/stopped state and user/assistant turns, call an OpenAI-compatible LLM, and synthesize spoken replies. The conversation WebSocket detects configured wake phrases in provisional text, uses silence-based end-of-thought, cancels TTS on barge-in, and streams audio bytes as binary frames.
- Closed sessions create one assembly/transcription job per `(stream_id, channel_index)`; transcripts store stream/channel columns and session transcript responses include an array of results.
- Finished jobs and their transcripts/audio metadata can be pruned after configured retention; blob deletion follows successful metadata removal.
- Legacy Redis workers, gateways, queue/state crates, old compose/config files, old migrations, plans, PRDs, and obsolete docs were removed. New server and model services remain in the workspace.
- Wake matching is substring-based, end-of-thought is silence-based, LLM calls are non-streaming, and there is no auth/quota yet. These are implementation limits, not hidden compatibility paths.

### Unified platform — draft range validation and final cleanup

- Client drafts are now decoded against the committed audio duration for their stream/channel and rejected when their range exceeds it. Drafts remain annotations and are not used as final-pass hints.
- Speaker matching policies may restrict matching to `speaker_ids`.
- Postgres-backed tests use a shared advisory lock so concurrently running test binaries do not truncate or claim each other's rows.
- `TranscribePolicy.speaker_ids` needs `#[serde(default)]`; older job policies omit it.

### v1 blockers — wake, turn detection, incremental live ASR, remaining legacy cleanup

- Wake matching now uses normalized Levenshtein distance over phrase windows with configurable `wake_phrase_tolerance` (default 0.3), not substring matching.
- Turn-taking requires transcript stability plus a completion cue; maximum silence is only a fallback, not the primary detector.
- Live provisional transcription now decodes PCM and sends only the new 500 ms+ segment to ASR, offsets timestamps, and appends to the accumulated provisional transcript. Decoding still reads the accumulated container each window.
- Removed legacy `admin/`, `admin-packages/`, old CI Redis setup, and old admin workspaces. CI now provisions Postgres and SeaweedFS for platform tests.

### v1 follow-ups — auth design, acoustic wake, streaming decode, multi-ASR ROVER

- Added detailed auth/tenant/quota design in `docs/auth-and-quotas.md`.
- Added `speaker_match_threshold` to job policy; worker validates 0..=1 and passes it to snippet matching.
- Added `sap-wake` acoustic abstraction with a sherpa-onnx streaming keyword-spotter backend behind the `sherpa` feature and server `acoustic-wake` feature. Text fuzzy matching remains the default cheap backend.
- Live sessions now use a persistent streaming ffmpeg PCM decoder to avoid re-decoding accumulated container audio; full decode remains a fallback and reconnect replay.
- Added Qwen3 primary and Parakeet tertiary HTTP clients, concurrent multi-model transcription, and weighted word-level ROVER reconciliation. Default weights: primary 1.0, tertiary 1.0, Whisper secondary 0.8.
- Primary timestamps are approximated across audio duration because Qwen3-ASR emits no token timestamps.

### Queues, priority, cancellation, retention, and runtime-based service names

- Work items have `queue` partitions and priorities 0/1/2; claims order by priority then availability and can subscribe to a queue set via worker config.
- Jobs accept optional queue/priority; session jobs derive them from policy and successor work inherits its job values.
- TTS cancellation now uses Postgres LISTEN/NOTIFY fanned out through an in-process broadcast channel; streams no longer query the database per chunk.
- Assembled session chunk metadata and blobs are deleted after assembly; final audio remains an audio object subject to destination lifecycle/retention.
- Added rate-limit and model-circuit-breaker design sections to auth/quota docs.
- Renamed model services by runtime/model: `vllm-qwen3-asr`, `vllm-qwen3-tts`, `torch-chatterbox`, `onnx-whisper`, `onnx-parakeet`, `onnx-diarization`.

### Streaming LLM, bounded live memory, Symphonia, window/source protocols, wake/listen

- Conversations now stream OpenAI-compatible SSE tokens, accumulate sentences, and begin TTS per completed sentence while later tokens generate.
- Live sessions keep only unprocessed PCM plus a temporary encoded spool file; reconnect skips already-transcribed samples. Persistent ffmpeg decoding remains for containers; Symphonia fallback handles delayed/unsupported streaming cases.
- Non-live decoding now uses Symphonia + pure-Rust Opus (`symphonia-opus`) and Rubato resampling, falling back to ffmpeg on errors.
- Workers use `ChunkedTranscriber` with bounded `asr_window_ms` (default 30s), invoking existing model APIs per window. ONNX ASR services added `/asr/source` storage-range fetch while retaining `/asr`.
- Postgres queue priority/partition tests added; TTS cancellation uses LISTEN/NOTIFY with in-process broadcast, no per-chunk DB polling.
- Model services renamed by runtime/model (`onnx-*`, `vllm-*`, `torch-*`).

### Addressing remaining limits

- LLM replies stream via SSE, accumulate sentence boundaries, and pipeline each completed sentence into TTS.
- Live sessions use Symphonia/Opus + Rubato streaming first with ffmpeg fallback; only unprocessed PCM and a disk spool remain in memory/disk.
- Worker windowing incrementally decodes into windows instead of decoding all PCM first.
- Audio stores can expose signed GET URLs; S3 implements them. Workers automatically use model `/asr/source` when signed URL exists, all configured models support sources, and no diarizer/embedding comparison needs local bytes.
- ONNX ASR services expose `/asr/source` for storage URL/range fetches while keeping legacy `/asr`.

### ASR evaluation corpus and scoring

- Evaluation normalization is independent of ROVER voting normalization: English folds diacritics while French and Spanish retain them, and apostrophes join adjoining letters.
- Per-model and consensus scores are captured from the same production `ChunkedTranscriber` run by wrapping each transcriber; model failures are excluded while successful consensus is scored.
- Mixed-language references have no timestamps: language is attributed from the word alignment, with insertions charged to the next reference language (or previous at the end).
- The pilot corpus uses pinned FLEURS development archives (float WAV, converted to mono PCM16) and AMI rows from the Hugging Face dataset viewer; a composed recording joins English, French, and Spanish turns for mixed-language scoring. Classroom and therapy audio remain uncovered.
- ONNX ASR responses contain subword tokens, not words. ROVER must reconstruct words from leading whitespace, whitespace-only boundary tokens, and attached punctuation before voting; voting on raw tokens split words into pieces and made consensus WER exceed 100%.
- Whisper large-v3 must be configured without a fixed language for multilingual scoring; auto-detection transcribes English, French, and Spanish natively, while the old fixed `en` setting translated French and Spanish to English.
- Composed recordings that switch languages inside one model request are not handled by the single-language ONNX services: Parakeet returns only the first turn while Whisper selects one language. Such recordings are reported separately as a known limitation.
- The ONNX services use the `sherpa-onnx` 2.0.4 crate with shared libraries; the older 0.1.13 crate had a C API layout mismatch with newer runtimes and segfaulted during recognizer creation. The upgrade also exposes token log-probabilities.
- Qwen3-ASR is served through the official `qwen-asr` package with its transformers backend; the previous custom vLLM adapter was never runnable. On CUDA it needs `gcc` and `python3-dev` in the runtime image because current Torch uses Triton for some ops.
- Qwen3-ASR, Whisper, and Parakeet all run through the ASR Docker profile. Qwen3 produces the best/equal natural-group scores and improves French consensus, but still drops the English turn in a single composed mixed-language request.
- ROVER is inclusion-biased: absence votes are not used to remove words because missing words can remove context an LLM could resolve. Model weights and confidence pick the winning variant and alignment but do not drop a proposed word.
- Evaluation normalization v2 collapses dotted initialisms (`U.N.` → `un`, `e.g.` → `eg`) before tokenizing; the previous split into `u n` charged two false errors for a correct acronym.
- Confidence is now returned by Qwen3 (generated token log-probabilities) and Parakeet (sherpa-onnx token log-probabilities); the Whisper sherpa-onnx decoder does not expose log-probabilities and falls back to confidence 1.0.
- ChunkedTranscriber uses earshot VAD to move 30-second boundaries into nearby silence gaps while preserving bounded streaming; the pilot includes a 33-second composed long-audio item to exercise this path.
- Default ROVER weights were recalibrated to Qwen3 1.0, Parakeet 1.0, Whisper 0.8 from public FLEURS/MLS/CommonVoice/LibriSpeech/TEDLIUM/VoxPopuli figures; Qwen3 and Parakeet are comparable and Whisper is consistently behind on shared benchmarks.
- Saved evaluation runs now persist word-level hypotheses per model chunk, and `sap-asr-eval rescore` (or `report --models`) re-votes consensus from saved data with changed weights. Models that were never invoked (for example when chunk decoding failed) have no chunk results and are excluded as unusable rather than scored as empty transcripts.
- Chunk boundary selection considers silence gaps that overlap the 25% window mark, not only gaps starting after it, so a long silence beginning before the mark still moves the cut.
- Whisper responses use sherpa-onnx's detected language when present; the Rust client maps `auto` and empty language responses to no language instead of treating `auto` as a detected tag.
- Consensus reports compare against every individual model as well as the best model, and text reports flag unparseable/empty-reference items as unscoreable.
- The ASR Docker profile binds its published ports to `127.0.0.1`; Qwen weight downloads are staged in a temporary directory and renamed only when complete. Pilot AMI acquisition verifies the dataset revision and manifest versions are immutable once written.

### Evaluation corpus format (issue #54)

- **Schema 2 with legacy compatibility**: manifests now carry top-level `sources` (each with a non-empty `allowed_uses` list) and item `source_id`/optional narrowing `allowed_uses`. Items can add optional `speaker_count`, `tags`, segment `speaker`/`start_ms`/`end_ms`, and `words` timings, plus `audio.variants` and fetchable `reference.file` entries. Schema 1 manifests still validate as evaluation-only so existing baselines do not break; the pilot was migrated to schema 2 with FLEURS/AMI uses derived from their CC BY 4.0 terms (all four uses).
- **Missing metadata is skipped, not passed**: `checks::item_checks` reports `Skipped` when a check's metadata is absent or only partially present, and `check_optional` centralizes the rule so future end-to-end checks cannot silently treat absent speaker/timing/word data as a pass.
- **One manifest, filtered runs**: `ItemFilter` and `Corpus::filtered` select by language, length, speaker count, noise, format, extra tags, and named subsets; `--quick` selects the `quick` subset. Primary and variant formats and sample rates are folded into the effective format tags (for example `webm`, `mp3`, `48khz`). `run` and `report` accept the same filter flags.
- **Variants and external references**: `acquire_pilot.py` is adapter-driven (`ADAPTERS` registry) with a `sources` array; presets generate WebM/Opus, MP3, and 48 kHz WAV from one source file with ffmpeg, and `reference_external` writes reference JSON under `references/` recording only path/checksum/URL in the manifest. `fetch` verifies and downloads variants and reference files; the runner resolves reference files before scoring.
- **Allowed uses enforcement (#59)**: One shared `allows_use` check backs `Corpus::item_allows`, `RunRecord::item_allows`, and all filtering helpers. `run`/`e2e`/`report`/`compare` require `evaluation`; `rescore`/`report --models` require `tuning`. Saved runs record each item's `RecordedUses` (source and effective uses) plus `excluded_by_allowed_uses`; older run files with no recorded uses are refused for tuning/training. Filtering leaves items out by default, prints counts/sources, fails under `--strict`, and errors when nothing remains. Rescored runs keep a tuning-exclusion marker so later reports re-filter the corpus the same way; report comparisons intersect items, and side-by-side comparisons restrict every run to the same allowed item set. Changing permission requires editing the manifest; there is no override flag.
  - **History note**: earlier #54 entry deferred mutation/tuning enforcement to #59; it is now implemented and enforced for every current tool, with the rule documented in `AGENTS.md` and `eval/README.md` for future tuning/training tools.

### Recordings API and client SDK foundation

- **Recording lifecycle composition**: recordings link to the durable session rather than duplicating audio/job/transcript state. Status is derived from session openness, session-assembly jobs, and final transcripts; `recording_events` is a monotonically increasing durable cursor used for reconnect replay.
- **Upload wire format**: both `/v1/recordings/{id}/stream` and `/v1/recordings/{id}/chunks` use a 48-byte header (`stream_id`, `channel_index`, `sequence_index`, `payload_length`, SHA-256) plus payload. The HTTP path calls the same validation/store function as WebSocket, so acknowledgements, duplicate detection, checksums, and resume progress cannot diverge.
- **Final checksum timing**: file uploads declare size at creation; whole-file checksum may arrive at finalize and is verified before closing the session. Assembly then runs from the same stored chunks. Chunk SHA-256 is verified on acceptance.
- **Provisional vs revisions**: provisional transcripts replace the current display and emit events, but revision history only includes final/superseded final rows. Retrying transcription replaces the prior final for the same session/part rather than adding a second current result.
- **Draft hints**: drafts are upserted by stable id/revision; worker only reads drafts when policy `draft_hints` is true, bounds them to 512 chars each/2048 total, and passes them to ASR adapters that support hints (Qwen prompt text, Parakeet-compatible header). Invalid or unsupported hints never fail final processing.
- **Local model registry**: Cactus Whistle is the fast default and handles unknown-language detection (and French); Moonshine Tiny is the fast known en/es model; high profile uses Parakeet only when WebGPU is reported, otherwise Moonshine Small where supported. Built-in runtime imports are optional/dynamic; pass a custom provider or asset resolver in constrained environments.
- **Model proxy**: `SAP_MODEL_MANIFEST` entries require a 64-hex SHA-256 per file. Downloads go to a temp file and are renamed only after hash/size verification; cached files require a matching `.sha256` marker. Client CSP therefore only needs the SAP server origin.
- **SDK framing compatibility**: the legacy capture frame remains the local OPFS format; delivery converts it to the server upload frame at send time (primary WebSocket and HTTP fallback both use the same conversion). Session/upload URLs in the SDK and service worker moved to `/v1/recordings/...`.

### Playwright recordings suite findings

- **Observer connect race**: `RecordingObserver.connect()` originally resolved before the event WebSocket opened, allowing events emitted immediately afterward to be missed. It now waits for the socket open event before resolving; reconnect callbacks catch open failures and let onclose schedule retries.
- **Partial enqueue resume**: if a tab reloads while `RecordingUploader.start()` is still persisting source chunks, the durable store contains only a prefix. Resume now computes the full chunk count, fills every missing sequence from the source before delivery, and waits for the full end sequence rather than trusting pending-only state.
- **Browser coverage**: the recordings Playwright suite runs on Chromium, Firefox, and WebKit against an in-memory recordings mock server covering REST, WebSocket/HTTP chunks, checksums, events, drafts, reload resume, model proxy assets, and React hook updates. Legacy MediaRecorder capture specs remain Chromium-only.

### Authentication and app ownership foundation

- **Ownership in repositories**: every app-facing store query now takes `ResourceOwner { tenant_id, app_id }`; cross-app IDs behave as missing rather than forbidden, while missing action scopes return `403`. Workers obtain ownership from the claimed work row, so speaker matching and worker writes cannot cross apps.
- **Credential lookup**: API keys are random 256-bit secrets with a recognizable prefix, stored as SHA-256 hashes. They are not passwords, so a slow hash only adds per-request cost without meaningful brute-force resistance.
- **OIDC mapping**: validated subjects must already map to a stored principal. Token claims never create tenant or app membership. JWKS refresh is throttled for unknown key ids so random-kid requests cannot force an upstream fetch per request.
- **Local development**: `SAP_AUTH_MODE=disabled` requires both an explicit flag and a loopback bind, creates a fixed local tenant/app/principal, and allows only the configured default audio destination.
- **Delegated recording grants**: grants are app-issued capabilities bound to one recording and user reference. Normal handlers reject grants by default; only recording read/upload/stream operations explicitly opt in through `require_resource`. Ticket consumption updates the row before transfer, so concurrent reconnects cannot both succeed.
- **SDK WebSocket tickets**: the SDK mints a fresh ticket for each WebSocket attempt using the current access token. Refreshing a token while that ticket request is in flight marks the attempt for immediate retry, because otherwise the refreshed connect call would attach to the already-failing attempt.
- **SDK ticket fetch binding**: native `fetch` must be bound to `globalThis` before storing it in a class field; calling an unbound fetch as a method throws in browsers and forces primary delivery onto the HTTP fallback.
- **Quota scopes**: policy/usage keys use `tenant`, `app`, or `user` with namespaced scope ids. User scope ids include the app id because external user references are app-local. A reservation checks every configured scope independently, so a tighter app or user limit cannot raise a tenant cap.
- **Quota settlement**: usage updates are set-based over reservation items; no timestamp values need decoding in Rust. Dropped reservation guards release asynchronously, and a periodic reconciler releases reservations left by crashed processes. Rate limits use a separate fixed-minute counter table and never consume quota.

### Idempotent server mutations

- **Claim visibility**: an idempotency claim is inserted and completed in the same transaction as the mutation. Other requests with the same key block on the unique index until that transaction commits, then replay its response; a failed mutation rolls back the claim and remains retryable.
- **Response bytes**: idempotency records store the response body as bytes rather than JSON so a replay preserves the original representation. Fingerprints hash the exact request bytes, so callers must reuse the same body when retrying.
- **Pending claims for external calls**: conversation turns commit an empty idempotency row with a claim token before calling the LLM, then insert the turn and response in one completion transaction. Concurrent duplicates poll the pending row instead of calling the LLM again; failed calls delete the claim, and abandoned claims older than five minutes can be taken over.
- **Path-scoped fingerprints**: mutations addressed by a resource path hash both the path id and exact JSON bytes, so reusing a key against another recording or conversation conflicts instead of replaying the wrong resource.
- **Quota-bearing idempotency**: idempotent job, session, and grant mutations attach their quota reservation inside the idempotency transaction, so replays neither double-reserve nor overwrite the original reservation.
- **Migration ordering**: idempotency and webhook migrations follow the identity and quota chain (`0019`–`0024`) so stacked branches do not share a SQLx migration version.

### Webhooks and server SDK boundary

- **Transactional fanout**: domain state changes insert the event and one delivery per matching active endpoint in the same transaction. Manual redelivery inserts a new delivery for the same event ID; receivers can therefore deduplicate by the event while seeing a fresh delivery ID.
- **Outbound destination checks**: webhook delivery requires HTTPS, rejects redirects and credentials in URLs, resolves once, rejects any non-public address, and pins the validated address in the HTTP client. Private destinations are intentionally not configurable.
- **Unknown event compatibility**: SDK events carry a `known` discriminant. Unknown signed events are acknowledged and passed to an optional hook, so older receivers do not retry forever when a server adds an event type.
- **Secret rotation verification**: both non-expired secrets sign deliveries during the overlap. The aggregate signature header contains multiple `v1` values and the receiver accepts any matching secret.

- **Conversation grants and connection quota**: conversation grants use the same opaque grant/ticket mechanism as recordings; conversation WebSockets accept only tickets and close when the grant expires. Open sockets hold a `ws_connections` reservation for their full lifetime, so concurrency is released on every disconnect path.

- **Failed-auth throttling**: failed attempts are counted in a durable per-minute table keyed by source IP plus a hash of the presented credential. The normal binary serves with connect-info so the source is the socket address; test servers without connect-info share the `unknown` source key.

- **Lifetime quotas**: job and session rows reference their concurrency reservation. Workers renew it with the lease, terminal job paths release it, and close/delete paths release session reservations. Stored bytes are enforced by audio-object triggers so every upload, assembly, speaker sample, delete, and retention path updates the same gauge.
- **Internal model auth**: processing clients accept an optional bearer token builder and model services read `SAP_INTERNAL_TOKEN` at startup. Health remains open for container probes; All 34 Python smoke/auth tests run through each service's uv environment (`uv run --frozen pytest`).

- **Job/session billing attribution**: sessions record the first grant user reference and internal assembly/transcription jobs inherit it; worker completion/renewal and quota charges use the job row, so per-user limits apply to background processing too. Jobs created together share one concurrency reservation and the last terminal job releases it.

### Live controller, capture wiring, and cleanup

- **PCM capture path**: `PcmAudioCapture` prefers an AudioWorklet with a ScriptProcessor fallback, resamples with a streaming linear resampler to 16 kHz mono, and emits fixed-duration timed frames. `LiveRecordingController` drives the local provider sequentially and uses server chunk acknowledgements to gate drafts (`acknowledgedSequence * timesliceMs`, conservatively one chunk behind the upload tail).
- **Fallback orchestration**: provider/load/capture errors and local lag beyond `maxLocalLagMs` stop PCM/local transcription and send `server_transcription` on the primary recording socket. Server JSON events are surfaced through DeliveryManager/PrimaryPath to the controller.
- **Success cleanup**: `RecordingUploader.finalize` deletes its durable local session after the server finalize succeeds; `RecordingsClient.delete` clears matching local storage; live sync relies on `ReliableAudioRecorder`'s existing sync-complete deletion and the controller refuses to finalize if sync did not complete.
- **Model runtime gaps**: real adapter APIs and pinned model manifests are intentionally left for a follow-up documented in `docs/model-loader-gaps.md`; custom providers and automatic server fallback are production-safe paths today.

### Python model services on uv

- `vllm-qwen3-asr`, `vllm-qwen3-tts`, and `torch-chatterbox` now each have a `pyproject.toml`, `uv.lock`, `.python-version`, and local `.venv`; `requirements.txt` files are removed.
- Model/GPU dependencies (vLLM, vLLM-Omni, Torch, Chatterbox) live in the `model` optional extra. Default `uv sync` installs only the HTTP-layer dependencies plus the `dev` group, so smoke tests run without GPUs or model weights; Dockerfiles install `--extra model`.
- All 31 Python smoke tests pass via `uv run --frozen pytest`, and each service starts under `uv run uvicorn serve:app` and returns `{"status":"ok","model_loaded":false}` on `/health`. Full model inference still requires GPU hardware and weights.


---

## Recordings SDK hardening (PR #3 review fixes)

- **Chunk object keys must be unique per write attempt**: deterministic
  `sessions/{session}/chunks/{stream}/{channel}/{sequence}` keys let a losing concurrent
  writer overwrite the winning chunk's bytes before its DB insert loses `ON CONFLICT DO
  NOTHING`. Chunks now use a UUID-suffixed key and delete their object on insert conflict
  or store error; the store row is the only publish point.
- **Finalize must hold the session row lock across verification**: checksum/size checks in
  a separate transaction from `close_session` let a late chunk commit after verification.
  `Store::finalize_session_with` locks the session `FOR UPDATE`, verifies committed chunks
  inside that transaction, and closes/schedules assembly atomically; chunk inserts block
  on the `FOR SHARE` check and fail once closed.
- **One current final transcript per session part**: added partial unique index
  `transcripts_one_final_session_part` on `(session_id, COALESCE(stream_id,0),
  COALESCE(channel_index,0)) WHERE status='final'`, plus session row locking in
  `complete_transcription` and deterministic `created_at DESC, id DESC` history ordering.
  Retries are rejected with `409` while any session job is queued/running.
- **Recording status events are emitted in job transactions**: `complete_assembly`,
  `complete_transcription`, and `fail`/expired-lease job failure derive the recording
  status from durable state and append a `status` event when it changes.
- **Retention treats recordings as atomic units**: recording-linked session jobs are only
  pruned when every job in the session is eligible, at which point the recording/session
  are deleted with their audio/chunk objects. Jobs for sessions without a recording keep
  the prior per-job pruning behavior.
- **`/v1/audio` links uploaded audio to a recording session**: `audio_objects.session_id`
  records the upload's session so the legacy upload + `POST /v1/jobs` flow attaches the
  created job to its published recording rather than leaving an unlinked job.
- **SDK transport seam**: `SdkTransport.fetch` is exposed so fallback HTTP uses
  the transport's injected fetch and `getHeaders`; WebSocket ticket handshakes remain
  deferred until the auth pass defines `/v1/live-tickets` (the current server has no auth
  enforcement and accepts query `access_token`).

### Merging recordings hardening with auth foundation

- **Migration versions**: PR #3's `0011_recording_integrity.sql` now runs after the
  foundation migrations; auth/ownership migrations were renumbered to `0012` through
  `0019` so every migration version stays unique and ordered.
- **Combined repository semantics**: recording/session/job/event/draft queries keep
  `tenant_id`/`app_id` ownership filters and quota reservations while adopting linked
  `/v1/audio` sessions, atomic `finalize_session_with` (owner-aware), unique chunk keys,
  revision history, draft-hint filtering, terminal status events, and retention cleanup of
  linked recordings. The SDK keeps both live-ticket minting over `SdkTransport.fetch` and
  injectable `openWebSocket`/transport seams.

## PR #2 review fixes

- **Stored bytes include staged chunks and user scopes**: migration `0020_stored_bytes_chunks.sql` adds `user_ref` snapshots to `audio_objects`/`session_chunks`, accounts both tables in the database triggers, and only increments the user-scope gauge when a session first gains a grant user reference. Assembly now deletes the staged chunk rows and inserts the assembled audio object in the same transaction, so bytes move from chunks to the final object without double charging; the worker deletes the chunk blobs after that transaction commits.
- **Quota settlement and reservation ownership**: reservations can settle actual usage (`settle_quota`/`Reservation::settle`), and transaction-scoped reservations (`reserve_quota_in_tx`) roll back with the work transaction instead of leaking from a separate pool connection. Conversation LLM calls reserve an input estimate before the provider and settle actual input+output estimate; conversation TTS reserves characters before synthesis. Worker processed-audio reservations are created before decode/model calls and settled once inside `complete_transcription`; failed attempts release theirs, so retries do not double-charge.
- **Live reservations and conversation cleanup**: recording/conversation creation prepares and validates inline grants before quota reservation, reserves `concurrent_live_sessions` with the grant `user_ref`, and cleans up sessions/conversations on failure. `stop_conversation` now closes the session and releases its reservation on both HTTP and socket stops; `/v1/sessions` creation and session WebSockets reserve their lifetime quotas too.
- **Live tickets and events stream auth**: migration `0021_live_ticket_principals.sql` makes `grant_id` nullable and stores principal/role/scopes/user_ref snapshots on tickets, so app API keys can mint single-use tickets for owned resources while grants still work. Ticket consumption happens in middleware for recording streams, recording event streams, and conversation streams; ticket failures are throttled by source and ticket hash and successful ticket handshakes count against `requests_per_minute`. `attach_events_stream` accepts matching recording grants via `require_resource`.
- **Worker/failed-auth details**: processed-audio estimation uses media-type byte-rate heuristics before model calls and settles actual transcript duration, with the settle operation idempotent on already-committed reservations. Failed-auth throttling keeps the credential-specific bucket but adds an independent per-source bucket so rotating guessed credentials still hits the source limit.
- **SDK and model proxy**: `RecordingObserver` mints a single-use `events` ticket per connection using the transport credential provider; `createProxyAssetResolver` accepts a credential provider or injected headers; model manifest/file reads accept valid delegated grants with `ModelsRead` permission. Grant revocation now requires the new `grants:manage` scope.
- **Deferred items documented**: `docs/auth-and-quotas.md` now states the implemented contract and explicitly lists OIDC mapping management/audit read/key-rotation overlap APIs, WebSocket message-rate and connect/minute limits, provider-reported token usage, and model circuit breakers as deferred.

## Merging auth foundation fixes into backend SDK

- **Migration ordering**: PR #2's `0011_recording_integrity.sql` shifted auth migrations to `0012`–`0021`; PR #4 idempotency and webhook migrations were renumbered from `0019`–`0024` to `0022`–`0027` so both branches' migrations remain unique and ordered.
- **Idempotent mutation quota accounting**: quota-bearing idempotent paths (job/session/conversation/recording creation) reserve quota with `reserve_quota_in_tx` inside the idempotency transaction instead of creating an external reservation before replay detection. Replays therefore create no quota reservation and still cannot bypass quota checks on first execution; conversation/recording idempotent branches also create grants and set session `user_ref` in the same transaction.
- **Live tickets in idempotent branches**: app-key and grant-backed tickets both have transactional store helpers (`issue_live_ticket_tx` / `issue_principal_live_ticket_tx`) carrying principal/role/scopes snapshots, so replaying a ticket request never mints a second ticket and app-key tickets support `events` and conversation `stream` operations.


## PR #4 review fixes

- **Idempotent response confidentiality**: idempotent response bodies are encrypted at rest with the configured `SAP_WEBHOOK_ENCRYPTION_KEY` (stored with a `sap-idem-v1:` prefix) and decrypted on replay. Responses containing `secret`, `token`, or `ticket` fields are refused with a configuration error when no key is configured, rolling back the mutation instead of persisting plaintext; legacy non-secret plaintext replay still works. An idempotency precheck now runs before JSON/semantic validation, so reusing a key with malformed or differently invalid input returns `409` instead of `400`, and completed responses replay before state-dependent validation.
- **Newer route idempotency**: speaker, conversation, and TTS grant creation, TTS request creation, and grant revocation now participate in the same idempotency store and conflict/replay behavior as the older mutation routes.
- **Session job events**: assembly jobs emit `job.created` with `audio_id: null`; retranscription jobs emit `job.created` with their assembled `audio_id`. `job.canceled` was removed from the advertised event set because there is no job cancellation endpoint or emitter yet; older receivers still acknowledge it as an unknown event.
- **Webhook retry and retention**: delivery failure is time-based against a 72-hour window from delivery creation (no fixed 12-attempt cutoff), and receiver `Retry-After` is clamped to the remaining window. Periodic maintenance prunes expired idempotency records/abandoned claims and terminal webhook deliveries plus unreferenced events older than seven days while retaining pending deliveries and recent rows.
- **Webhook SSE/SSRF hardening**: the outbound client disables system proxies with `.no_proxy()` so the pinned resolved address is always used; IPv6 checks reject NAT64, 6to4, Teredo, IPv4-compatible, and unspecified ranges. SDK webhook verification checks declared `Content-Length` early and stream-reads with a 1 MiB cap so chunked oversized bodies cannot exhaust memory.
- **SDK transport boundary**: only requests marked `idempotent: true` honor caller `Idempotency-Key` headers, retry, or refresh credentials; raw safe GETs now retry/refresh too. Retry-After sleeps are capped by `maxDelayMs`, and the per-request timeout and caller abort listener stay attached to response body streaming instead of being cleared after headers.
- **OpenAPI and generated client**: `/openapi/public.json` and `/openapi/admin.json` are documented, the route inventory is generated by the same macro that registers Axum routes and tested against both documents, live tickets are a recording/conversation union, webhook status codes and response schemas are corrected, Idempotency-Key headers are advertised only on idempotent operations, and binary uploads/streaming responses are typed as `BodyInit`/`Response`. WebSocket operations are documented with `101` + `x-websocket` and explicitly rejected by the generated HTTP client. Zod schemas are generated from `openapi/public.json` into `src/zod.ts` by `scripts/generate-zod.mjs` (`bun run generate:zod`), including webhook envelope/event payload schemas; the managed client and webhook verifier consume those generated schemas, request objects are strict where OpenAPI sets `additionalProperties: false`, and contract tests verify component coverage, validation behavior, and generated-source freshness via `generate-zod.mjs --check`.

## Resumable transcription stages (2026-12-26)

- **Stage results live in Postgres** (`processing_stage_results`, migration `0028`): each row is keyed by `(job_id, stage, stage_index)` and stores the audio metadata, effective policy, model identity, result JSON, and fencing token. `sap-store` only returns a cached result when all identity columns match and validates the active work lease with `FOR UPDATE` on save, so stale workers get `LeaseLost` instead of overwriting newer results. Rows cascade-delete with their job during retention and recording cleanup.
- **Checkpointing stays in `sap-processing` through a `StageStore` trait**: `ChunkedTranscriber` saves each completed `asr_window` result and loads matching windows on retry, while `ProcessingPipeline` saves/loads `diarization` turns; `Transcriber::transcribe_tracked` defaults to untracked `transcribe` for live/eval callers. Models expose `model_identity()` (service URL/kind and window size/weights) so saved results follow model changes. `TranscribePolicy::hints` now skips deserialization but serializes, allowing the effective policy identity to include draft hints without letting clients inject them.
- **Worker retries**: speaker matching still runs in the worker after the pipeline, but because ASR windows and diarization turns are cached, retries of diarization or speaker matching do not repeat ASR. Tests cover stopping the worker during ASR, diarization, and speaker matching, plus store-level identity/fencing/retention checks.

## Dependency and clippy audit (2026-12-24)

- **Rust upgrades**: updated direct workspace/crate dependencies to latest stable majors (axum 0.8, reqwest 0.13, earshot 2, hickory-resolver 0.26, jsonwebtoken 12, rubato 5.1, thiserror 2, tokio-tungstenite 0.30, hmac 0.13, sha2 0.11, base64 0.23, aes-gcm 0.11, toml 1, tower 0.5, tower-http 0.7) and refreshed `Cargo.lock`. Axum 0.8 required `{param}` route paths, native-async `FromRequestParts`, `OptionalFromRequestParts` for `Option<AuthCaller>`, and manual extension lookup for optional `ConnectInfo`. Rubato 5 uses `Async::new_sinc` plus audioadapter buffers; earshot 2 exposes `Score::as_f32` via `predict`; sha2 0.11 digest output needs explicit hex encoding; aes-gcm 0.11 requires `TryFrom` nonces.
- **Removed unused dependencies**: workspace `figment`, `pgvector`, `rand`, `getrandom`, and `tokio-test`; `sap-audio`'s unused `thiserror` and `tracing`; `sap-server`'s unused `utoipa`; `onnx-parakeet`'s unused `tower-http` and `tempfile`; `onnx-whisper`'s unused `anyhow` and `tokio-test`; duplicate `reqwest` dev-dependencies in both ONNX ASR services. `sap-server` now inherits workspace `chrono`, and `onnx-parakeet` uses workspace `tower` 0.5.
- **CLI/JS/Python/tooling**: updated Bun catalog/packages and lockfile (TypeScript 7 requires explicit `"types": ["bun"]` for the server SDK tests), updated Python locks where resolvable (`vllm-qwen3-asr`; `vllm-qwen3-tts` and `torch-chatterbox` stay at their newest resolver-compatible set because latest vLLM/chatterbox pins conflict), pinned GitHub Actions to current SHAs, and bumped the cargo-chef builder image to Rust 1.99.1.
- **Clippy/test cleanup**: fixed dependency-related deprecations/clippy warnings (boxed ffmpeg child for `large_enum_variant`, rustls provider builder in the HTTPS webhook test). Reqwest 0.13's rustls/webpki client rejects a CA certificate used as an end-entity certificate, so the test receiver now uses a test CA plus leaf certificate with SAN `localhost`/`127.0.0.1`. Removed the two unused client SDK imports and wired `PcmCaptureOptions.onError` into start-failure handling.

## Tracing and error-handling follow-up (2026-12-24)

- **Tracing is the observability layer**: restored/added `tracing` across all runtime crates (`sap-audio`, `sap-audio-store`, `sap-processing`, `sap-store`, `sap-worker`, `sap-asr-eval`, `sap-wake`) and kept existing service spans. `sap-domain` remains pure data types with no runtime instrumentation. Server and model-service binaries initialize an `EnvFilter` from `SAP_LOG_FILTER` or `RUST_LOG` (default `info`) and support `SAP_LOG_FORMAT=text|json`; `sap-server` also accepts `[logging] filter` and `format` in its TOML config. Spans use `skip_all` for payloads and secrets.
- **`thiserror` for custom errors**: `ApiError`, `AuthError`, `TtsError`, `UploadError`, and worker `HandlerError` now derive `thiserror::Error` (replacing the remaining manual `Display` impl). `sap-audio` has no custom error enum—its public I/O helpers return `Box<dyn Error>`—so it does not need `thiserror`.
- **Why the removed dependencies were invisible**: `tokio-test` is only a utility crate for mock time/IO; `#[tokio::test]` comes from `tokio`'s `macros` feature. `pgvector` was never referenced in the unified platform: migration `0004_speakers.sql` stores `embedding double precision[]` and matching is computed in Rust (`speaker_match.rs`), with `docs/speaker-snippets.md` listing pgvector as future work. `rand`/`getrandom` were not direct dependencies anywhere: randomness comes from `Uuid::new_v4()` (OS CSPRNG through `uuid`'s `v4` feature) for IDs, API keys/grants/tickets, webhook challenges, and AES-GCM nonces; evaluation bootstrap uses its own deterministic seeded RNG. `figment` belonged to old pre-unification config; `services/sap/src/config.rs` now layers `SAP_CONFIG` TOML with environment overrides using `toml` + `serde`. `utoipa` was also unused because `services/sap/src/openapi.rs` builds both OpenAPI documents and their shared schemas manually, covered by contract tests.
- **UUIDv7 for entity identifiers**: `uuid` now enables the `v7` feature. Domain IDs, database entity IDs, quota reservations, webhook deliveries/events, and server resource IDs use `Uuid::now_v7()` so primary-key indexes receive time-ordered values. Security-sensitive random material stays UUIDv4: API key/grant/ticket generation (`generate_api_key`), webhook signing secrets/challenges, idempotency/AES-GCM nonces, temp-spool suffixes, and object-key uniqueness suffixes.

## Auto-detected ASR language (issue #24)

- **Qwen3-ASR already detects language**: the bundled `qwen-asr` runtime's
  `parse_asr_output(decoded, user_language=...)` returns `(language_name, text)`. The
  service previously discarded the first element and the OpenAI-style response had no
  language field. It now maps Qwen's canonical names (all 30 supported languages, with the
  existing ISO-code hint table expanded to match) back to lowercase language codes and
  returns them in a top-level `language` field (`null` when unknown). This is additive, so
  existing chat-completions fields are unchanged.
- **Client no longer fabricates English**: `PrimaryHttpTranscriber` reads top-level
  `language` (ignoring empty/`auto`) and only falls back to an explicitly requested
  `TranscribePolicy.language`; with neither it reports `None`. The inference path's
  language field is still the source of truth for ROVER.
- **Language consensus is weighted**: `rover_vote` previously took the first non-empty
  `Transcript.language` in input order, so the primary model's label always won. It now
  sums model weights per reported language; ties keep the first-reported language. Empty
  and blank labels are ignored.

## Consensus word timestamps (issue #23)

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

## Language-aware ROVER consensus (issue #25)

- **Model language capabilities live on `Transcriber`**: `supported_languages()` returns
  static lowercase language code lists for Qwen3-ASR (`QWEN3_LANGUAGES`, 30 languages),
  Whisper large-v3 (`WHISPER_LANGUAGES`, 99 languages), and Parakeet-TDT 0.6B v3
  (`PARAKEET_LANGUAGES`, the 25 European languages; it excludes `zh`, `hi`, and `ko`).
  `None` means unrestricted for test/custom transcribers. `ChunkedTranscriber`,
  `ProcessingPipeline`, and the evaluation `RecordingTranscriber` forward the declaration.
  `MultiModelTranscriber` skips calling a model when an explicitly requested language is
  outside its declaration, and `rover_vote_hypotheses` drops a model whose reported
  language or consensus language is outside its declaration.
- **Hypotheses are merged only within one detected language**: language labels are
  normalized to a base code (`zh-CN`/`zh` and a few aliases like `fil`/`tl` match), weighted
  language voting picks the consensus language, and only hypotheses in that language merge.
  A hypothesis with no detected language may merge only when its model declares support for
  the consensus language. `rover_vote` remains as an unrestricted-capability wrapper around
  `rover_vote_hypotheses`. Evaluation rescoring maps saved `ModelKind` values to the same
  capability lists so re-voting matches production.
- **Parakeet/Whisper services no longer default a missing `X-Language` to `en`**; missing
  or `auto` headers stay unknown, so Parakeet does not falsely report English for source
  requests without a language hint.
- **No-space text aligns per character**: words containing Han, kana, Thai, Lao, Khmer,
  Myanmar, or Tibetan characters are split into character alignment tokens with distributed
  timing, voted per character, then regrouped into words that concatenate without spaces.
  Space-delimited scripts keep word-level alignment. This fixes Mandarin whole-sentence
  slots and mixed-script output such as `Watching 我今天感觉很焦虑`.
- **Single-model-word policy confirmed**: consensus stays inclusion-biased within the
  consensus language. A word or character proposed by only one eligible model is kept;
  tests cover word-level and character-level single-model insertions, while cross-language
  hypotheses and unsupported-language models are excluded.

## Silent audio windows (issue #22)

- **All-empty hypotheses are successful empty transcripts**: when at least one hypothesis is
  provided and every one has no recognized words, `rover_vote_hypotheses` returns a final
  transcript with no utterances instead of an error. An empty hypothesis list still errors,
  as does a non-empty list whose words are all filtered out by language support/consensus;
  `MultiModelTranscriber` continues to fail when every model call returns an error.
- **Silent windows skip model calls**: `ChunkedTranscriber` runs the earshot VAD over each
  decoded window before WAV encoding and model dispatch, reusing the same detector used for
  silence-aware chunk boundaries. Windows without detected speech produce no utterances and
  never reach the inner single- or multi-model transcriber, while speech windows keep their
  absolute offsets.


## Transcript agreement scores and review flags (issue #51)

- **Agreement is per consensus utterance**: `Utterance` now carries `agreement_score:
  Option<f64>`, `flagged_for_review: bool`, and `contested_spans: Vec<ContestedSpan>`
  (`{start_word, end_word, start_ms, end_ms, text, margin}`), all serde-defaulted so
  legacy stored transcripts load unscored. `ChunkedTranscriber` offsets contested-span
  times with the window; diarization splits preserve score/flag and keep spans overlapping
  each split.
- **Two models use WER, three or more use ROVER margins**: two contributing hypotheses are
  scored by normalized token WER (`quality = 1 - WER`); three or more use
  `compute_three_way_from_margins` over per-word margins. A slot's margin is the winning
  vote weight divided by the total weight of all participating models in the consensus
  language, not just votes present in that slot. This is what makes a word proposed by one
  model lower the score; the old slot-local denominator gave such words margin `1.0`.
  Single-hypothesis results (single configured model, one surviving success, or one model
  after language filtering) are unscored rather than perfect agreement. `sap-processing`
  exposes `qa` (ported WER/margin/flag tests) and `rover_vote_hypotheses_with_threshold`;
  existing ROVER wrappers use the `0.7` default.
- **Threshold plumbing**: `TranscribePolicy` accepts per-request `qa_flag_threshold` and
  `MultiModelTranscriber` stores the global default via `with_qa_flag_threshold` (wired
  from `SAP_QA_FLAG_THRESHOLD` / `[worker].qa_flag_threshold` in `services/sap`). Worker
  validates the policy threshold and multi-model rejects out-of-range values; the scoring
  threshold is strict (`score < threshold`).
- **API/SDK/OpenAPI**: transcript utterance fields and `TranscriptContestedSpan` are
  required in the OpenAPI schema, regenerated `packages/sap-server-sdk/openapi/public.json`
  and zod output, and updated `types.ts`/`api-types.ts` manually because
  `openapi-typescript` was unavailable without installed Node dependencies.
- **Eval test audio**: the base `sap-asr-eval` runner tests wrote silence, which
  `ChunkedTranscriber`'s post-#22 VAD skips, so their stub transcribers were never called;
  the fixture now writes speech-like signal separated by silence.
- **Calibration hook**: `sap-asr-eval` captures per-utterance QA metadata in
  `CapturedTranscript.qa_utterances` (only when scored) for both runs and rescoring.
  `eval/tools/calibrate_qa_threshold.py` aligns scored consensus utterances to
  human-verified references and reports precision/recall/F1 by threshold. The default
  `0.7` has **not** been checked against real model errors on the #43 corpus yet; the
  script and docs implement the hook/tooling and its unit test uses synthetic data only.

## Model provenance in transcripts (issue #33)

- **Transcript content is JSONB**: `model_provenance` lives inside the existing `transcripts.content` JSONB, so no migration is needed. The field uses `#[serde(default)]` so transcripts stored before this change still deserialize with an empty list.
- **Model identities before manifests (#34)**: processing HTTP clients carry default model/version identities matching the bundled images (`qwen3-asr`/`1.7b`, `whisper-large-v3`/`large-v3`, `parakeet-tdt`/`0.6b-v3-int8`, `pyannote-segmentation`/`3.0`, `3dspeaker-embedding`/`eres2net-base`) and expose `with_model` plus `with_manifest_id` builders. `ModelProvenance.manifest_id` is nullable and ready for the manifest registry; config-driven wiring is deferred to #34.
- **Degraded consensus visibility**: `MultiModelTranscriber` keeps failed models as `failed` entries with their error while returning the remaining successful transcript. Provenance merging is keyed by model/version/purpose/manifest id and lets failure dominate success across pipeline windows, while skip reasons are cleared if another window succeeded.
- **Skipped embedding**: `match_speakers` records a `skipped` embedding entry when there are no enrolled candidates, no diarized speakers, non-WAV input, or no speaker audio to embed, so a missing speaker assignment path is visible in the transcript.
- **OpenAPI SDK generation tooling**: `openapi-typescript@7.13.0` crashes under the pinned TypeScript 7.1.2 package (`ts.factory` undefined). The regenerated `api-types.ts` was produced with the same `openapi-typescript` version under TypeScript 5.9.3 in a temporary tool directory; `generate:zod` and `generate:client` ran normally with the repo Bun install.

## Issue #47 — Rolling correction for live transcripts

- **Turns are live utterances**: the unified platform's live processor emits transcript utterances rather than the old fast-tier `turn_end` event. Completed utterances are the turn boundary, so correction triggers and windows are utterance-snapped by construction and a single long utterance fires only after it completes.
- **Postgres replaces Redis/shared volume**: durable checkpoint state (`rolling_correction_state`), deduplicated turn IDs (`rolling_correction_turns`), claimed windows (`correction_windows`), and emitted corrections (`recording_events` with `event_type = 'correction'`) all live in Postgres. Correction audio is decoded from configured audio-destination session chunks, and the diff runs in `sap-processing`.
- **Stable references**: `Word` gained an `id` UUID (serde default keeps older JSON readable); correction spans carry `utterance_id`, optional `from_word_id`/`to_word_id`, word indices, timestamps, and old/new text. Unworded utterances still diff via tokenized text anchored to the utterance ID.
- **Late corrections cannot overwrite finals**: window completion re-checks for a final transcript inside the transaction; if present the window is marked `skipped` and no correction event is written. The SDK also refuses to apply corrections once transcript status is `final`/`superseded`.
- **Reconnect survival**: corrections are ordinary ordered recording events, so WebSocket replay, `after` cursors, and `GET /v1/recordings/{id}/events` deliver missed corrections; SDK controllers reapply correction events after replaying or refreshing the provisional transcript and deduplicate correction IDs in `RecordingObserver`.
- **GPU cap**: the worker role spawns `SAP_ROLLING_CORRECTION_CONCURRENCY` correction loops (default 1). Each loop processes one claimed window with a 30-second model timeout and failures are skipped instead of retried, matching best-effort correction semantics.
- **Test database migrations**: existing local `sap`/`sap_test` databases carried a different migration history (`VersionMismatch`/old rows), so verification used a fresh `sap_issue47_test` database.

## Diarization audio body limit (issue #20)

- **Explicit 512 MiB body limit**: `onnx-diarization` now builds its router through
  `handler::router`, applying `DefaultBodyLimit::max(512 MiB)` to `/diarize` and `/embed`.
  Axum's 2 MB default only allowed ~65 s of 16 kHz mono PCM16 audio (~32 KB/s); a 3-hour
  WAV is ~346 MB. The full body is still buffered in memory and decoded to `f32` samples
  (~691 MB), so the service needs roughly 1 GB of heap headroom per large request in
  addition to model memory. Streaming/storage-source ingestion remains future work.
- **Speaker matching clips are capped at 30 seconds**: `match_speakers` previously
  concatenated every utterance for a speaker, so a long recording could exceed the old
  `/embed` body limit and blow up embedding memory. `collect_ranges` now stops at
  `MAX_EMBED_CLIP_SECONDS` (30 s) of audio per speaker cluster.

## Diarization non-WAV audio support (issue #21)

- **Root cause of WebM failures**: `ProcessingPipeline` and `HttpDiarizer` forwarded the
  original encoded bytes unchanged, while `onnx-diarization`'s `/diarize` and `/embed`
  handlers used `hound` WAV decoding only. The service now uses `sap-processing`'s shared
  `decode_pcm16k` decoder (Symphonia/Opus + Rubato, ffmpeg fallback), which also resamples
  48 kHz WAV to 16 kHz mono PCM before the 16 kHz sherpa-onnx diarizer and embedder, fixing
  previously compressed turn times.
- **One source decode per job**: `ProcessingPipeline` decodes to canonical 16 kHz mono WAV
  once and passes the same `AudioInput` to ASR and diarization. When speaker matching is
  configured, the worker decodes first and passes that WAV through the pipeline and
  `match_speakers`. Canonical 16 kHz mono PCM16 WAV has a header-only fast path in
  `decode_to_wav` and a direct sample path in `decode_pcm16k`, avoiding repeat codec
  decoding/resampling; `ChunkedTranscriber` still streams WAV incrementally to bound memory.
- **Speaker matching now uses the shared decoder**: `match_speakers` previously used
  `hound` directly and silently skipped any non-WAV input. It now calls `decode_pcm16k`
  (16 kHz fixed sample rate) and encodes clips with `pcm16k_to_wav`; the test fixture
  `crates/sap-processing/tests/fixtures/tone.webm` is a generated 0.5 s Opus/WebM tone,
  keeping tests independent of a runtime ffmpeg binary.
- **Session format**: Sessions default to `audio/webm`, so the worker path that decodes once
  before the pipeline/embedder also covers assembled session final audio; the separate
  `source_url` shortcut remains disabled whenever an embedder or diarizer needs local
  audio.

## Keyterm biasing and per-request prompts (issue #44)

- **Policy JSON carries biasing fields**: `TranscribePolicy` now has `keyterms`
  (`string | { keys: string[] }` entries) and `prompt`. Jobs, sessions, recordings,
  conversations, and recording retries persist them inside their existing JSONB policy;
  APIs validate shape and limits at create time and the worker validates again. Limits are
  128 keyterms, 128 characters per spelling, 2048 total keyterm characters, and a 512
  character prompt. Validation errors never echo raw keyterm or prompt text because they
  are patient data.
- **Only primary ASR biases**: Qwen3-ASR receives the prompt as its own sibling text item
  and expanded keyterms as `Use these key terms for guidance: ...`; the Python service
  joins non-language/non-instruction text items into Qwen's free-form system `context`
  (capped at 4096 characters) instead of its previous hardcoded empty context. Whisper and
  Parakeet do not support biasing: they ignore the fields and append model-labelled notes
  to `Transcript.warnings`, which are propagated through chunking, ROVER, the pipeline,
  live provisional transcripts, and stored final transcripts. Warnings and logs never
  contain prompt/keyterm values.
- **Matches are per-utterance metadata**: keyterm detection runs as a post-processing pass
  (worker after reconciliation and live session per window, never inside a model decode).
  `Utterance.keyterms` carries `{ key, value, start_index, end_index, confidence, replaced }`
  with character offsets into the utterance text (end exclusive); a group's canonical key
  is its longest spelling and cleanups recompute rather than append. The shared
  `sap_processing::text::process` span engine is ported from the pre-redesign stack so
  find/replace, filler, and name-replacement issues can reuse the same offsets.
- **SDK generation environment**: `openapi-typescript` 7.13 crashes at startup with the
  repository's TypeScript 7.1.2 (`ts.factory` undefined). `api-types.ts` was regenerated
  using TypeScript 5.9.3 for that step; `generate-zod.mjs` and `generate-generated.mjs`
  work unchanged. Re-check this when upgrading SDK tooling.

## Find/replace and premade modes (issue #45)

- **Mode resolution happens before ASR and post-processing**: `TranscribePolicy::resolved()`
  merges the selected `pharmaceutical`/`legal` bundle into the effective policy in both
  the worker and live session window paths, so mode prompting/keyterms reach primary ASR
  while merged find/replace rules reach final text post-processing. The merge keeps mode
  keyterms first with exact-equality deduplication, lets request find/replace entries
  override same-key mode entries in place, and lets a request prompt fully replace the mode
  prompt. Unknown modes are rejected by policy validation.
- **Shared rewrite helper preserves word consistency**: `sap_processing::rewrite` applies
  char-based `TextEdit` spans to utterance text and words together. Single-word rewrites
  keep word timestamps; multi-word replacements merge covered words with the first word's
  start and last word's end; filler-style deletions remove covered words without retiming
  neighbors. The same `remap_offset` helper maps keyterm/find-replace matches into final
  post-rewrite coordinates, so published `keyterms[]` offsets always index final text.
- **Standalone vs combined offsets**: `find_replace::apply_find_replace` retains the
  pre-redesign contract of reporting pre-rewrite offsets while still updating text/words;
  `postprocess::postprocess_with` is the published pipeline and remaps every match into
  final text coordinates, reporting annotate-only and rewritten matches together.

## Optional filler-word filtering (issue #46)

- **Runs last in shared post-processing**: `TranscribePolicy.filter_filler_words` defaults
  to `false` and flows through existing policy JSON into async jobs, live session windows,
  and retries. `sap_processing::postprocess` removes fillers from the post-rewrite utterance
  text, applies the same char-based deletion edits to the word list, and then remaps keyterm
  and find/replace matches through both rewrite and deletion edits so published offsets index
  the final text. A keyterm phrase containing a removed filler therefore still reports a
  valid final-text span. Deletions that leave a whitespace-only span now attach that
  whitespace to the preceding word's suffix, keeping concatenated word texts equal to the
  final utterance text.
- **Per-language conservative lists**: Ported `filler_words`/`remove_fillers` cover English,
  Mandarin, Hindi, Korean, Spanish, and French with standalone alphabetic-token removal that
  keeps punctuation and one adjacent whitespace run. Unlisted languages and absent language
  are no-ops. Words with common non-filler senses such as "like" are intentionally absent so
  meaningful uses are preserved.

## Speaker labels, candidate names, and channel settings (issue #52)

- **Candidate names live on the speaker row**: migration `0032_speaker_candidate_names.sql`
  adds `speakers.candidate_names text[] NOT NULL DEFAULT '{}'`. Speaker creation accepts an
  optional `candidate_names` list, `GET /v1/speakers/{id}` and `POST /v1/speakers` return
  it, and both SDKs expose it. Matching carries the list on `SpeakerCandidate` and returns
  matched `ResolvedSpeaker` records from `match_speakers`.
- **Labels override display names at match time**: `TranscribePolicy.speaker_labels` is
  keyed by the matched speaker's `external_id`; when present it replaces the candidate's
  `display_name` in `Speaker.name` and supplies the resolved label for replacement.
- **Name replacement reuses #45 rewriting**: `sap_processing::name_replace` builds literal
  rules from matched candidate names and runs them before post-processing through
  `text::process` + `apply_utterance_edits`, so text and word timestamps stay aligned and
  later keyterm/find-replace offsets index the final text. Fold-equivalent names shared by
  speakers with different labels are dropped; identity replacements are skipped; keyterm
  annotations are not modified by the pass. `replace_labels_in_transcript` defaults to
  `true` (manual `Default` impl matches serde default).
- **Per-channel settings resolve per field**: session channel jobs carry `channel_index` in
  their policy; `TranscribePolicy::for_channel()` overlays the matching
  `channel_speakers[index]` fields and falls back field-by-field to top-level settings. The
  worker resolves channel settings before ASR, speaker matching, and post-processing.
- **SDK generation**: `openapi/public.json` was dumped from the server example and the Zod
  schemas/client regenerated with Bun scripts; `api-types.ts` was updated to match the new
  OpenAPI schemas because `openapi-typescript` is still incompatible with TypeScript 7.1.2.

## Long-session E2E and model-service CI (issue #29)

- **Model-service CI is a separate path-filtered workflow**: `.github/workflows/model-services.yml`
  runs `cargo test -p onnx-whisper -p onnx-parakeet -p onnx-diarization` only when those
  service paths, their shared crates (`sap-processing`, `sap-audio`, `sap-domain`),
  dependency lockfiles/toolchain, or the workflow change. The unconditional `cargo check`
  step was removed from the platform job. The workflow restores the shared Cargo cache but
  does not save it, avoiding a save race with the platform job on `main`.
- **Two bugs found by the long-session fake-model test**: `assign_speakers` in
  `sap-processing` took utterance words with `std::mem::take` and dropped them when a
  window had only one diarization speaker, leaving final transcript utterances with empty
  `words` (speaker matching still worked from utterance ranges, so short tests missed it);
  and `rover_vote` returned an error when every successful ASR hypothesis for a silent
  window had no words, which would fail `MultiModelTranscriber` jobs on long silent
  stretches. Single-speaker splits now restore the words, and all-empty hypotheses produce
  an empty final transcript while a completely empty hypothesis list still errors.
- **Fake models are served by real handlers**: `sap-e2e` implements deterministic engines
  against `onnx-whisper::handler::AsrEngine`, `onnx-parakeet::handler::AsrEngine`, and
  `onnx-diarization::handler::{Diarizer, SpeakerEmbedder}`, then mounts the real handlers on
  loopback. `onnx-parakeet` gained a library target so its handler can be used outside the
  binary, matching `onnx-whisper`. This links the sherpa-onnx shared libraries even without
  model weights or a GPU.
- **Separate local crate keeps platform CI light and ignored**: `crates/sap-e2e` is a
  workspace member but is not in any CI package list; its long-session tests are
  `#[ignore]`d. It runs the full path through the public API and worker loops against a
  disposable Postgres database, uses `ffmpeg`/libopus to generate the one-hour two-speaker
  WebM/Opus fixture, and checks the assembled bytes, the trailing short window, long
  silence gaps, and matched speaker external IDs. A debug run takes about three minutes,
  mostly Opus decode/resample.
- **Fixture speakers need a gap**: contiguous turns at different frequencies were merged
  by the fake detector into one segment; the schedule leaves a short silence between
  speakers, matching realistic turn gaps. The RTX 4090 real-weight procedure is documented
  in `docs/long-session-e2e.md`; the real-weight run itself is not checked in here, and the
  compose `asr` profile now includes `onnx-diarization` on loopback port 8082.

## Streaming live transcription and latency benchmark (issue #32)

- **Stateful live model protocol**: `sap-processing` now has a WebSocket streaming model client and `LiveModelRouter`. Each live track opens one persistent model session, sends raw 16 kHz mono PCM chunks, receives cumulative `partial`/`final`/`turn_end` events followed by `ack`, and carries decoder state across chunks. `onnx-parakeet` exposes the matching `/stream` endpoint when `PARAKEET_STREAM_MODEL_PATH` is configured; `PARAKEET_STREAM_MODEL_TYPE` defaults to `nemo_transducer` for FastConformer-TDT models.
- **Live models are separate from final-pass models**: `sap-server` builds `live_transcriber` only from `[live]` / `SAP_LIVE_*` configuration (`SAP_LIVE_FALLBACK_URL`, `SAP_LIVE_FAST_LANGUAGES`), never from `SAP_ASR_*`. Per-language fast URLs are selected by normalized language with multilingual fallback, and a fast-model connect failure retries the fallback.
- **Independent tracks**: `LiveSession` keys decoders, spools, pending PCM, streaming sessions, and provisional transcripts by `(stream_id, channel_index)`. Provisional transcript rows are stored per track with a nullable `processed_samples` column (migration `0028_live_provisional_tracks.sql`) and each track supersedes only its own previous row.
- **Exact reconnect**: reconnect loads each track's provisional transcript and `processed_samples`, replays its stored chunks into a fresh decoder/spool, and skips exactly that sample prefix; the old 1,000,000 ms cap was removed from both replay and fallback full-decode paths. New audio opens a fresh model stream after the persisted boundary, so prior text is retained and unprocessed audio is replayed once. Audio buffered after the last published chunk is intentionally replayed.
- **Why the first split WAV chunk decodes fewer samples**: Symphonia's streaming WAV/container reader buffers part of a packet/container until more bytes arrive (a 1 s WAV split at 0.5 s yields 6,912 samples before the next chunk). `processed_samples` follows actual decoded output, so reconnect replays from the exact decoded boundary rather than assuming fixed chunk durations.
- **Latency benchmark**: `sap-asr-eval live-bench` runs WAV audio through the streaming client with fixed chunks (optionally real-time paced), reports p50/p95/max send-to-first-text latency, and enforces p95 <= 1,000 ms and max <= 5,000 ms. `sap-processing` unit tests cover protocol state, routing, and benchmark math with mocks; actual model/GPU latency numbers require a deployed streaming model and are unverified here.

## On-device model loaders (issue #31)

- **Cactus browser distribution**: the browser runtime is the independent Apache-2.0
  `cactus-needle@0.3.0` package (`cactus-needle/browser`), not `@cactus-compute/cactus`
  (which is Python-only). Its browser API is `createWhistle({model, modelSha256, cache,
  abortSignal})`, `Whistle.transcribe(...)`/`stream(...)`, and `Whistle.close()`. Because
  the package is loaded with a dynamic import, browser harnesses and apps must provide the
  packaged worker/wasm assets and an import map or bundler resolution for
  `cactus-needle/browser`.
- **Moonshine 0.1.6 is English-only for streaming**: `sttDependencies` in
  `@moonshine-ai/moonshine-wasm@0.1.6` returns streaming manifests only for
  `tiny_streaming`/`small_streaming` English (`tiny-streaming-en`,
  `small-streaming-en`); `es` is unknown for those architectures. The model enum is numeric
  (`TinyStreaming=2`, `SmallStreaming=4`), streaming uses
  `Transcriber.load({files, modelArch})` + `createStream()`/`addAudio`/`transcribe`, and the
  default WASM build needs COOP/COEP for `SharedArrayBuffer` unless rebuilt single-threaded.
- **Parakeet artifact names and memory**: `parakeet.js@1.4.4` loads URLs (not raw bytes), so
  the SDK downloads verified bytes into blob URLs. The pinned Parakeet v3 int4/int8 hybrid
  repo is `efederici/parakeet-tdt-0.6b-v3-onnx-int4@9828da00...` (`encoder-model.int4.onnx`,
  `decoder_joint-model.int8.onnx`, `vocab.txt`); the older `encoder-model.int4.onnx` name
  does not exist in `ysdede/parakeet-tdt-0.6b-v3-onnx`. `ParakeetModel` has no public
  `close()`, so cleanup releases `encoderSession`/`joinerSession`/`decoderSession` when
  present, clears caches, and revokes blob URLs. WebGPU session compile failures are retried
  with `backend: "wasm"`.
- **Moonshine manifest hashes**: the CDN `quantized_26_07_30` `.ort` files are not
  byte-identical to `moonshine-ai/moonshine-streaming`'s Hugging Face files (different sizes
  and missing `tokenizer.bin`), so the pinned manifest uses SHA-256 digests of the exact
  pinned CDN files. Manifest/schema fields `license` and `attribution` are optional in the
  server model descriptor and default to `null` for older manifests.
- **Tooling**: `openapi-typescript@7.13.0` crashes on the TypeScript 7 runtime API
  (`ts.factory` is gone) when regenerating `api-types.ts`; `openapi/public.json`,
  `zod.ts`, and `generated.ts` were regenerated normally, and the two new fields were added
  to `api-types.ts` manually. `bun install` does not install optional peer dependencies;
  `cactus-needle` is a dev dependency for the browser test, while Moonshine/Parakeet remain
  optional peers for consumers.

### Varied English, French and Spanish evaluation corpus (issue #55)

- **FLEURS has no speaker ID**: the TSV's first column is the parallel sentence ID shared across languages (for example `1620` appears in both English and French), and there is no speaker column anywhere in the FLEURS TSV or dataset schema. The adapter now records it as `sentence id`, uses the archive member as a recording-level session, and documents that cross-clip speaker identity is unknown.
- **Idempotent acquisition and verification**: `acquire_pilot.py` checks manifests and file checksums before network work through `cached_item`; reruns reuse verified items and skip downloads. It verifies every primary, variant, and reference file before writing the manifest, supports `--verify-only`, and refuses data directories inside the repository.
- **Licence review and targets**: `eval/acquisition/corpus-v1.json` records review evidence for FLEURS, AMI, SUMM-RE (CC BY-SA 4.0, references externalized), and PriMock57 (LICENSE.md is CC BY 4.0; mock employees, no real patients). Bangor Miami stays unused pending consent/privacy review (GPL-3.0). Per-language/category targets and gaps are in `eval/COVERAGE.md` and written to `eval/corpus/coverage-v1.json` on acquisition, including the known Spanish conversation gap.
- **AMI full meetings and long audio**: AMI's Hugging Face copy only provides utterance chunks, so the full-meeting adapter fetches the official mirror Mix-Headset/Array1-01 audio plus the pinned manual annotations zip and builds timed speaker turns. Long corpus targets use composed repeats of a full meeting with minimum-duration checks (`>1h`, `>2h`), since individual AMI meetings are about 20-36 minutes.
- **SUMM-RE viewer limit**: the full SUMM-RE dev/test parquet row groups exceed the Hugging Face dataset viewer scan limit; the spec uses the small `example` conversation until a Parquet/Ortolang acquisition path is added.

### More languages in the evaluation corpus (issue #56)

- **Qwen3-ASR language list**: the installed `qwen-asr` runtime's `SUPPORTED_LANGUAGES` has 30 canonical names (16 shared with Parakeet v3 plus 14 Qwen-only); the old service map only covered 15 codes and fell back to auto-detect for the rest. `vllm-qwen3-asr` now maps every supported ISO code and language name/alias (including `cmn`, `yue`, `fil`/`tl`, `fa`, `mk`, region suffixes, and case variants), and returns HTTP 400 for an unknown language hint instead of silently auto-detecting. Omitting the hint still auto-detects.
- **Space-less scoring**: languages written without spaces (`zh`/`cmn`, `yue`, `ja`, `th`, and the generic profile lists `lo`, `km`, `my`, `bo`) now normalize to character tokens and score edit distance per character; reports record the unit (`word` or `character`) per group. `NORMALIZATION_VERSION` is now `3`. Spaced languages, including Hindi and Korean, remain word-scored. Every language in the 39-language corpus has a normalization profile test.
- **Per-language normalization rules**: English folds diacritics; German expands `ß`/umlauts; Greek strips tonos and folds final sigma; Russian folds `ё`; Arabic and Persian normalize script variants and diacritics; Turkish lowercases dotted `İ` without leaving a combining dot; generic apostrophe/punctuation handling applies to the rest. Adding a new language such as Swahili (`sw`/`sw_ke`) requires only a FLEURS spec entry and manifest tag, no code change.
- **Model language capabilities**: runner model configs now accept an optional `languages` list. Evaluation runs guard each model transcriber so unsupported languages are not called or voted on, and reports list `unsupported` domain/language groups without counting them as missing or scoring them. Omitting `languages` preserves legacy unrestricted behavior; this does not change production ROVER language voting (#25 remains separate).
- **AISHELL-4 format and licensing**: OpenSLR SLR111 `test.tar.gz` (4.9 GiB, 20 test meetings) contains `test/TextGrid/<meeting>.TextGrid` long-format multi-tier TextGrids (tier name is the local speaker id, intervals carry Chinese text with inline `<sil>`/`<$>` non-speech markers) and `test/wav/<meeting>.flac` 8-channel 16 kHz recordings. The adapter streams the archive once, extracts channel 0 to mono PCM16 with ffmpeg (no beamforming/multi-channel mix), parses speaker turns, and externalizes reference text under `references/`; converted audio and transcripts never enter git, so the CC BY-SA 4.0 share-alike term does not apply to repository content. All included meetings are test-split because training archives are much larger.
- **39-language FLEURS mapping**: the pinned FLEURS revision uses configs such as `cmn_hans_cn` for Mandarin `zh`, `yue_hant_hk` for Cantonese, `fil_ph` for Filipino, and `fa_ir` for Persian. The spec lists Mandarin, Hindi, and Korean first after the existing en/fr/es clips; each additional language gets 3 dev and 5 test clips. Parakeet v3 covers 25 European languages, Qwen covers 30, leaving multi-speaker gaps outside Mandarin (AISHELL-4) and the existing en/fr/es sources.

### Single-model evaluation mode (issue #57)

- **Protocols, not model families**: model `kind` values are now wire protocols
  (`qwen_chat`, `onnx_asr`, `onnx_asr_source`, `onnx_diarization`) with the old
  `primary`/`secondary`/`tertiary`/`diarization` names accepted as aliases. Unknown names
  deserialize as `ModelKind::Custom` and resolve through the public `ModelProvider` trait;
  `ModelConfig.manifest` is the clean selection hook for the model registry (#34), and the
  built-in HTTP provider rejects it with an actionable error until a manifest-backed
  provider is registered. A `ModelProvider` also supplies diarizers, so `run --task
  diarization` uses the same corpus, filters, resume, and metric hooks.
- **Single-model runs skip consensus**: `EvaluationMode::Single` runs the one selected model
  and records only that model system, while `Consensus` stays the default for existing
  configs. `run --model <name>` selects one model from a multi-model file and switches to
  single mode. Old saved runs deserialize with defaults (`asr`, `consensus`, `given`,
  no timings or diarization) so previous baselines still compare.
- **Language detection is measured, not hidden**: `LanguageMode::Auto` omits the expected
  language from `TranscribePolicy`. Reports compare the model-reported chunk language with
  the single reference language and print per-language counts and accuracy. The current
  Qwen client still invents `en` when no language is requested (#24), so auto-detection runs
  now expose that failure instead of hiding it.
- **Resume uses atomic per-item writes**: `run` writes the full record atomically after
  every completed item and resumes by default when the output exists, skipping any item
  present in every expected system. Resume refuses mismatched stage, mode, language mode,
  window, settings, or model specs; `--overwrite` starts fresh. Peak GPU memory is sampled
  in the background with `nvidia-smi` (global device maximum in MiB) and injected through a
  probe hook in tests; the field is omitted when no probe is available. Latency and audio
  duration are recorded per item so reports can compute RTF and mean/median/p95 latency
  without rerunning models.
- **Side-by-side comparison**: `compare --run a.json --run b.json ...` reuses the same
  scoring function as `report`, picks each run's consensus when present or its sole model
  otherwise, and emits per-group WER plus performance/detection summaries in text or JSON.
  Shared CLI parsing and filter helpers are public for #58.
- **Acceptance in single-model mode**: `check_local_acceptance.py` applies thresholds
  directly to the sole model when the report has no consensus system, while full
  multi-model acceptance still requires all configured models and the consensus gap.

### End-to-end evaluation mode (issue #58)

- **Readiness and isolated API runs**: `sap-asr-eval e2e` checks `sap-server` `/health`, an authenticated `/v1/recordings?limit=1` request (which exercises the server's Postgres connection), the Postgres host/port parsed from `--database-url`/`DATABASE_URL`, and every configured model service `/health` (plus optional diarization/embedding `/health`) before creating any test data. It uses unique upload titles, speaker external ids and an `e2e_run_id` policy marker, writes temporary WebM/Opus files outside the repository, and deletes every recording, speaker, and temporary file in a cleanup pass even when checks fail.
- **Transports, scenarios, and format coverage**: every selected corpus item is uploaded through the recording chunks/finalize API and read back through the recording snapshot, transcript, and ranged audio endpoints; live sessions stream binary chunks over the session WebSocket and close via the client protocol for the quick subset (or first selected item). WebM/Opus uses a manifest variant when present and otherwise transcodes the first short item with `ffmpeg`; long acquisition specs now request generated `webm_opus` variants so the long composed recordings cover both long and WebM/Opus paths when acquired. Speaker matching enrolls each reference speaker of the first selected timed multi-speaker item from a clipped reference turn, restricts matching to those speakers, and asserts the returned `external_id` labels; it is reported skipped when the selected corpus has no such item.
- **Structural and margin checks**: output words are scored with the existing normalization/score code against `--max-wer` (default 0.25), language tags are compared with the reference set, speaker count uses `--speaker-count-margin`, speaker turns use overlap with `--turn-overlap`, and reference turns must overlap output timing within `--timing-margin-ms`. Structural failures always fail regardless of margins: failed jobs/parts (assembly vs transcription identified from whether audio was assembled), missing audio (ranged audio readback), empty transcripts, out-of-order utterance/word times, and times past the audio end. The report names each failed recording label (item + scenario) and stage, and output stays compatible with `report`, `compare`, `rescore`, and the single-model acceptance script.
- **Known expected failures**: with real diarization/embedding services, long recordings hit #20's request-size/body-limit problem and WebM/Opus hits #21's non-WAV diarization gap; the end-to-end mode deliberately reports those as failures rather than skipping them. A verified live run with real weights/GPU still needs the RTX 4090 machine; tests use an in-process fake HTTP/WebSocket server and a TCP listener for Postgres readiness.

### Accuracy measurement and baselines (issue #43)

- **Metrics need timing and speaker metadata, reported only when present**: report
  computes frame-based DER (10 ms frames, optimal speaker assignment over intersecting
  speech), speaker-attributed WER (hypothesis words are attributed with diarization
  turns when recorded, mapped to reference speakers by maximum temporal overlap, or by
  reference-turn timing otherwise), and word/turn timestamp accuracy. Items lacking
  speaker labels, timed turns, or word timings omit the corresponding metrics instead
  of reporting a misleading score. All-zero model word timings are treated as absent
  because capture synthesizes zero timestamps when a model returns no word times.
- **Model versions and hardware travel with saved runs and reports**: `RunRecord` now
  records an optional `hardware` string (`--hardware` on `run`/`e2e`), and reports
  include `models` (name/kind/version/weight/languages), `hardware`, `diarization`, and
  an aggregate `rover` summary. `eval/tools/aggregate_baseline.py` refuses measured
  baselines without model versions and non-synthetic hardware, and requires the ROVER
  summary whenever a consensus system exists.
- **Synthetic fixture baseline is labelled, not a measurement**: checked-in
  `eval/baselines/synthetic-fixture.json` comes from hand-written transcripts/turns in
  `eval/baselines/fixtures/` to exercise scoring and demonstrate ROVER beating each
  synthetic model. The real RTX 4090 `corpus-1` baseline remains pending and requires
  the acquired corpus and running model services.
- **Split and source independence in `corpus-v1`**: dedicated test-only FLEURS clips
  feed the composed code-switching item, while single-source composed/derived items
  (long repeats, noisy/speakerphone transforms) keep the source session and split.
  Acquisition now rejects composed/derived items that cross dev/test splits and rejects
  therapy/clinical/medical items unless they declare a synthetic, acted, or explicitly
  permitted recording source (PriMock57 is tagged `acted_mock`).
- **Synthetic noisy and speakerphone transforms**: FLEURS does not provide noisy-room or
  speakerphone recordings; the spec derives deterministic pink-noise and band-limited
  compressed versions of test clips with ffmpeg, keeps their human-verified text, and
  records `derivation`/`derived_from`/`microphone` tags while staying in the source
  session.
## Model registry and validated pipelines (issue #34)

- **Manifest identity is the model version**: each TOML manifest describes one immutable
  model id/version with one checksummed weight object, declared capability stages,
  licence/commercial-use metadata, and a backend kind. Reload compares new manifests
  against the previous registry snapshot and rejects changing an existing id/version in
  place, so promotion/rollback requires publishing a new version.
- **Commercial use is enforced when a model is selected, not when it is catalogued**:
  registries may hold restricted candidates, but pipeline validation rejects any selected
  model whose licence does not allow commercial use while `commercial_use` (default true)
  is enabled. The error names the model, version and SPDX licence in plain language.
- **Backend validation happens at config load**: the built-in `sidecar` factory validates
  HTTP(S) URLs and wire protocols (`qwen_chat`, `onnx_asr`, `onnx_diarization`) for the
  exact stage before any session starts. Native, ONNX and vendor backends are registered
  through the same `BackendFactory`/stage trait contracts; if no factory is registered at
  config load the pipeline is rejected instead of failing mid-session.
- **Weights are fetched by nodes from S3 with a verified cache**: manifests contain
  `s3://bucket/key` weight URIs; `ModelCache` streams to a temporary file, checks declared
  size and SHA-256, and renames only after verification. Cache paths include the checksum
  so a new version never overwrites retired cached weights.
- **Manifest edits affect later sessions/jobs only**: `ModelPipelineRuntime` hashes manifest
  contents, validates and builds a new immutable snapshot on change, and keeps the previous
  snapshot if the change is invalid. Live sessions capture their snapshot (including the
  ASR transcriber) at start; workers resolve the current full pipeline per job.

## In-process Candle inference tier (issue #48)

- **Design amendment**: in-process Rust inference (`native`, primarily Candle, and
  `onnx`) is an allowed execution tier under the #34 registry/backend contracts beside
  separate HTTP `sidecar` services; pipelines may mix tiers per immutable model version.
- **Candle Qwen3-ASR feasibility**: `candle-transformers` 0.11.1 has Whisper and Qwen3
  text models but no `qwen3_asr` audio encoder/conditional-generation class. The pinned
  Qwen3-ASR-1.7B config is `Qwen3ASRForConditionalGeneration` with a 24-layer 128-mel
  audio encoder and Qwen3 thinker; a port needs the audio encoder/projector, multimodal
  embedding assembly/logprobs, and parity evaluation. Qwen3-ASR stays sidecar-only for
  now; Whisper is the first native ASR backend.
- **Native Whisper backend**: new `sap-candle` crate implements `BackendFactory` for
  `BackendKind::Native`, loading Candle Whisper (safetensors + tokenizer + mel filters)
  from a safely extracted verified weight tar or directory. It maps decoded segments to
  canonical transcripts with approximate word timings and supports `cuda`/`metal`
  features plus `SAP_CANDLE_DEVICE`. Workspace `unsafe_code = deny` is preserved by using
  Candle's buffered safetensors `VarBuilder` instead of mmap.
- **any_tts evaluation**: `any-tts` 0.2.0 is a real Candle TTS crate with a native
  `ModelType::Qwen3Tts` backend for `Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice`, local path
  and in-memory asset-bundle loading, and optional feature selection. It needs both the
  model and speech-tokenizer assets and currently exposes mostly whole-utterance
  synthesis; integrating streaming under #34 and GPU validation remain follow-up work.
- **Failure isolation**: `FaultIsolatedTranscriber` runs model calls in a spawned task
  under a semaphore with a queue timeout and converts panics/task failures into
  `TranscribeError`; Candle inference additionally runs in `spawn_blocking` with
  `catch_unwind`. Weight path propagation to factory `BackendOptions` now lets any
  in-process backend consume verified cached artifacts. The API role logs a model
  pipeline load failure and keeps serving instead of failing startup; worker-only still
  fails fast. Abort builds/GPU driver faults remain process-level and require a
  worker/sidecar tier.
- **Benchmark hooks**: `sap-processing::benchmark_transcriber` measures per-request
  latency, mean/p95, wall time, success counts, and `/proc/self/status` VmHWM peak RSS
  for any transcriber at a chosen concurrency; real-weight accuracy/speed/GPU numbers
  are unverified in this change because no model weights or GPU were available.

## Iroh clustering and automatic placement (issue #50)

- **Design amendment**: the unified platform design now records that gossip carries only
  placement/load/session-affinity metadata, never jobs or sessions; Postgres stays the
  only authoritative durable store; weights still download directly from S3 into each
  node's verified cache; distributed KV-cache sharing stays out of scope.
- **Iroh crates**: adopted `iroh` 1.7.0 and `iroh-gossip` 0.103.0 (both require Rust 1.91;
  workspace toolchain is newer). `iroh-gossip` messages are not authenticated by the
  protocol, so `sap-cluster` wraps every payload in an Ed25519-signed envelope using the
  sender's endpoint key; admission additionally requires either an explicit node-id
  allowlist or a shared join secret HMAC. Envelopes include a random incarnation so a
  restarted node can rejoin immediately, plus a monotonic generation to ignore stale
  gossip.
- **Serialization pitfall**: JSON map keys must be strings, so `ModelKey` serializes as
  `id@version` rather than a struct/object; otherwise `desired_models` maps fail to seal
  advertisements with "key must be a string".
- **Deterministic placement**: every node computes the same plan locally from gossiped
  advertisements (hardware fit filter, least assigned models, then load, then node id),
  with ordered rendezvous fallbacks. Placement is intentionally independent of the
  local loaded set; depending on loaded models made join rebalancing oscillate between
  nodes. `ModelHost` receives load/unload actions and the local advertisement updates
  only after successful hooks.
- **Session affinity**: `SessionRouter` pins a session while its primary is healthy and
  fails over to ordered healthy candidates on drain/leave/expiry; in-memory state is
  rebuilt from Postgres/acknowledged input rather than migrated. If no node is healthy it
  returns `NoHealthyNode` without touching durable state.
- **Server wiring**: `[cluster]`/`SAP_CLUSTER_*` config is optional and disabled by
  default, so single-node needs no cluster configuration. When enabled the server starts
  iroh gossip, advertises hardware, configured pipeline models, and active request load
  (transcriber wrapper plus periodic reporter), and validates discovery/admission config
  at load. The cluster crate's automatic `ModelHost` load/unload loop is tested with a
  recording host over local iroh networking; wiring the server's static model pipeline to
  per-model load/unload and remote execution across nodes remains a follow-up (documented
  in `docs/clustering.md`).
- **Verification**: unit tests cover admission/expiry/placement/session failover; a local
  in-process iroh test with two nodes on `127.0.0.1` (relay disabled) verifies join,
  automatic balanced model load/unload, rejection of a wrong-secret peer, and takeover on
  graceful shutdown. Real multi-host relay/NAT, DNS TXT discovery against a live DNS
  server, and network-partition timing are not verified here.

## Compliance levels and per-session overrides (issue #35)

- **Compliance metadata lives on every model manifest**: `[compliance]` declares a
  backend's `level`, `zero_retention`, and `foreign_residency`. Remote backend defaults
  are conservative (`open`, retained, foreign) so existing manifests without the table
  do not accidentally pass strict sessions; `native`/`onnx` default to `local`.
- **Levels carry implicit qualifiers, and sessions may tighten or override them**: `local`
  and `private` require zero retention and no foreign residency; `baa` permits retention
  but not foreign residency; `open` permits both. A session may always tighten; any
  looser level or qualifier needs `compliance:override` and a reason when configured.
  `loosest_level` is a hard ceiling even for override keys. The resolved requirements are
  written back into `policy.compliance` so jobs, live sessions, and the audit trail
  (#36) all see the same effective policy.
- **Filtering happens per session snapshot, not by dropping stages**: `ValidatedPipeline::permit`
  filters multiple ASR slots down to permitted models, but an ASR or diarization stage
  with no permitted backend is a hard error at session start/job execution. Filtered
  snapshots are cached per requirement set and invalidated on manifest reload.
- **Legacy HTTP endpoints are treated as open**: `[worker]` ASR URLs and `embedding.url`
  have no manifest compliance declaration, so strict sessions reject them instead of
  guessing they are private. Operators who need a strict level must move those backends
  onto manifests with explicit retention/residency declarations.
- **Other data categories share the same check**: `RuntimeCompliance` carries profiles
  for embeddings, rescorers and shadow models and exposes `check_backend` with
  `ComplianceData` variants so later stages (#37/#53) enforce the same session
  requirements for audio, hints, transcripts, embeddings, rescorers and shadow models.
- **Test database note**: the pre-existing local `sap_test` database was stuck at
  migration 11 with a legacy row lacking `tenant_id`; compliance integration tests were
  verified against a fresh `sap_issue35_test` database instead of mutating the shared one.

## External API and Postgres speaker sources (issue #53)

- **Named-source configuration keeps credentials out of policies**: sysadmins define
  `[speaker_sources.sources.<name>]` API/Postgres entries in server config and allow
  them per app in `app_speaker_sources`; job policies store only source name and bounded
  user ids (max 100). `NamedSpeakerSource` uses `deny_unknown_fields`, so legacy
  per-request URL/connection/table fields are rejected at request creation, and the
  policy is normalized before persistence. Credentials never enter Postgres policy rows,
  API responses, audit details or error strings.
- **One `SpeakerSource` trait, three implementations**: stored speakers reuse the
  existing enrollment embeddings; external API and Postgres sources decode and embed
  snippets at match time without writing back. Missing rows/404s/undecodable or
  oversized snippets are skipped and recorded in `Transcript.skipped_speaker_ids`
  rather than failing the job.
- **External snippets follow #35 compliance**: every external source resolves a
  `ComplianceDeclaration` conservatively as remote(`open`, retained, foreign) unless
  declared otherwise, is checked for audio and embeddings at request validation and
  worker execution, and bypasses the snippet cache when the session requires zero
  retention. The process-memory cache is keyed by tenant/app/source/user, bounded and
  expiring; `Cache-Control` `no-store`/`no-cache`/`max-age`/`must-revalidate` is respected with the
  configured two-hour default.
- **SSRF and SQL hardening**: API config rejects URL credentials/query/fragment,
  allowed hosts must include the base host (defaulting to it), fetches restrict requests
  to configured approved hosts with path-encoded user ids, disable redirects and proxies,
  and bound time and response bytes (10 MiB). Postgres identifiers use the strict allowlist and double quoting, values are
  bound, connections are ephemeral and run in `SET TRANSACTION READ ONLY` with
  statement/query timeouts.

## Model audit log and export sinks (issue #36)

- **Audit records are written in the resource transaction where possible**:
  session/recording/conversation/job creation writes the planned model records and
  outbox rows in the same transaction (or deletes the just-created session/recording
  before returning an error when a non-transactional path fails the audit write).
  Live previews and transcription workers call `ensure_model_audit`, which compares
  the latest event for the session/job with the active model snapshot and appends a
  new event only when models, compliance requirements, override details or effective
  parameters change; this covers mid-session manifest reloads without per-chunk
  duplicate rows.
- **Hash chain is global with a retention anchor**: `model_audit_records` uses a
  single locked chain head and a database trigger that rejects all UPDATEs and any
  DELETE unless the transaction sets `sap.audit_prune = 'on'`. Retention pruning
  deletes old rows and advances `anchor_seq`/`anchor_hash` (or clears the anchor
  hash when all rows are pruned) so verification can still validate the retained
  chain while detecting missing or forged links. The chain hash uses HMAC-SHA256
  with a database-stored random key (or `SAP_AUDIT_HASH_KEY`) and includes every
  stored field plus a canonical `clock_timestamp()` string.
- **Sensitive values are keyed-hashed before insert**: caller/patient references,
  override reasons, and sensitive parameter keys (`hints`, `speaker_ids`, etc.) are
  replaced with `hmac-sha256:<digest>` strings before persisting; lookups by raw
  override reason hash the input with the same key.
- **CloudTrail Lake and generic webhook share one outbox table**: each record/sink
  pair gets an `audit_outbox` row in the audit transaction. The dispatcher claims
  with `FOR UPDATE SKIP LOCKED`, signs CloudTrail `PutAuditEvents` requests with
  SigV4 (service `cloudtrail-data`, credentials from config or AWS_* env), posts
  webhook payloads, and retries with backoff up to ten attempts.
- **Shadow models extend the validated pipeline**: `[pipeline].shadow` uses the
  same manifest validation and ASR backend compatibility checks as primary slots,
  is filtered by compliance requirements, participates in weight preparation, and
  is audited with purpose `shadow`. No shadow runtime invocation path existed yet,
  so the pipeline validates/configures them and records their inclusion; executing
  shadow evaluations in parallel remains follow-up work.

## Evaluation gate, golden set, and shadow mode (issue #37)

- **Golden set commit is the manifest byte digest, not only its version string**:
  `sap-asr-eval run` and `e2e` record `corpus_commit = sha256(manifest bytes)` on each
  saved run, and `sap eval` refuses candidate/current runs whose version or commit
  differs from the golden manifest. Golden-set validation rejects non-permissive or
  unverified licenses, missing attribution or source records, disallowed evaluation
  use, and clinical audio without synthetic/acted provenance. The checked-in
  `golden-v1` set uses CC BY 4.0 FLEURS/AMI plus acted-mock PriMock57.
- **Clinical entity recall uses explicit tags with a deterministic fallback**:
  items may declare `clinical_entity` tags; otherwise clinical domains extract a
  small vocabulary (for example `chest pain`, `headache`) and dosage patterns
  (`<number> <unit>`). Unmeasured threshold slots fail closed rather than passing.
- **Shadow selection is deterministic per session and model**: `share` is validated
  in `0.0..=1.0` (default `1.0`) and hashed from the session key/model id, so retries
  and reconnects stay in one arm. Shadow stages are built through the same backend
  factory and chunking path as primary ASR, are filtered by session compliance, and
  run as detached tasks after the primary transcript is committed. Shadow errors are
  logged only and cannot modify primary output.
- **Promotion/rollback rewrites the active manifest file and records history in
  Postgres**: `model_versions` stores immutable manifest TOML plus active/retired
  timestamps; `sap models promote|rollback` atomically rewrites the active manifest
  for the model so the runtime reload takes effect for new sessions only. Live
  sessions now keep the transcriber snapshot captured at start instead of swapping
  mid-session.
- **Retired weights are marked and pruned only after audit retention**: the runtime
  writes `.retired_at` next to cached weights removed from a new snapshot; active
  bindings clear the marker (covering rollback), and the retention worker prunes
  retired cache directories only once `audit.retention_seconds` has elapsed.

## Weekly model scout workflow (issue #38)

- **Hugging Face LFS metadata provides deterministic checksums**: the model file tree
  endpoint (`/api/models/{id}/tree/main?recursive=true`) returns `lfs.oid` as a
  SHA-256 digest and `size` for weight files, so the scout does not download weights
  to compute checksums. It picks the largest weight file with an LFS digest and
  marks the candidate for review when only a single-file checksum is available.
- **Deterministic fields are computed before drafting and never overwritten**: the
  architecture classifier reads `config.json`/tags, licence resolution reads
  `cardData`/tags against the checked-in table, and weights come from the HF tree.
  The AI request has only `model`, `temperature` and two messages (no tools,
  functions or tool choice), wraps model-card text as untrusted data, and only
  supplies descriptive fields; a failed/missing AI call leaves `# UNKNOWN` markers
  while still opening the candidate PR.
- **Publishing is idempotent through branch/issue markers**: open PRs on the scoped
  branch are reused, unsupported-architecture issues use an HTML marker so one
  issue stays open per architecture, and the weekly digest uses a date marker.
  Snapshot changes go through their own PR because nothing is merged
  automatically; a second scan against the updated snapshot is a no-op.
- **Read and write permissions are split across jobs**: the scan job has only
  `contents: read` (plus the optional AI secret), while the publish job alone has
  repository write permissions and uses `gh auth setup-git` because checkout sets
  `persist-credentials: false`. Actions remain pinned to commit SHAs.
- **Verification gap**: offline unit tests cover scanning fixtures, deterministic
  classification/licences/checksums, AI request/fallback behavior, digest and
  idempotent publishing. Real GitHub Actions execution, live HF/GitHub API calls
  and a live AI provider call were not exercised in this environment.

### Pluggable diarization backends and speakrs (issue #49)

- **speakrs has no explicit min/max speaker-count API** in 0.8.1: `PipelineConfig` exposes AHC threshold and VBx settings, not fixed cluster targets. `SpeakrsDiarizationBackend` enforces `max_speakers` by merging the closest speaker centroids and enforces `min_speakers` by lowering the AHC threshold and retrying up to three times, keeping the result with the most speakers. It cannot invent speakers when the audio has no evidence for the requested minimum; both limits are exercised with a fake engine.
- **Reusable centroids and a shared embedding space**: `DiarizationResult::speaker_centroids()` returns L2-normalised WeSpeaker centroids, and `EmbeddingModel` extracts enrollment embeddings from the same model. `DiarizationBackend` returns both turns and embeddings, `match_speaker_embeddings` accepts precomputed embeddings, and the in-process backend uses `speakrs-0.8.1/wespeaker-voxceleb-resnet34` as its sample model id.
- **Long recordings are chunked with right context**: 2-3 hour audio runs as 30-minute windows with 10-second overlap, speaker labels are reconciled across chunks by centroid cosine similarity, and turns are clipped to each chunk core. Decoding still materialises the full 16 kHz mono PCM buffer (~690 MiB for three hours); per-chunk inference state is bounded. The onnx-diarization HTTP service also accepts bodies up to 512 MiB so a 3-hour PCM16 WAV can be compared over HTTP.
- **No default switch without measurement**: the platform config defaults to the existing HTTP sherpa-onnx service and the sidecar defaults to `DIARIZATION_BACKEND=sherpa`. speakrs is opt-in via config; `eval/models.diarization.json`, `sap-asr-eval run --task diarization`, and `eval/tools/compare_diarization.py` provide the same-audio DER comparison path from #43. The real run on acquired audio/weights is pending; no DER numbers were fabricated.
- **Speaker-sample re-embedding**: `speaker_samples` gained `embedding_model` (migration `0028`, existing rows `legacy`). `sap-server` re-embeds samples whose recorded model differs from the configured embedder's `model_id()` from retained audio at startup and every six hours; HTTP deployments set `embedding.model`/`SAP_EMBEDDING_MODEL` when changing embeddings.
- **DiariZen is not added**: its code is MIT but published weights are CC BY-NC 4.0 because training included RAMC, MSDWild, and DIHARD-3; speakrs models are Apache-2.0 code plus MIT segmentation, CC BY 4.0 WeSpeaker embeddings, and CC BY 4.0 PLDA/VBx parameters.

## sap-server image and Compose stack

- **Image build dependencies**: the `sap-server` binary uses rustls through `reqwest`/`jsonwebtoken`, which pulls in `aws-lc-sys`; the cargo-chef builder installs `build-essential`, `cmake`, and `pkg-config` so its CMake build succeeds without the sherpa-onnx toolchain.
- **Runtime glibc must match the builder**: `cargo-chef:latest-rust-1.99.1` is now Debian 13 (trixie, glibc 2.41), so a `debian:bookworm-slim` runtime (glibc 2.36) fails at startup with `GLIBC_2.38`/`GLIBC_2.39` not found. The `sap-server` runtime stage uses `debian:trixie-slim` instead. Existing ONNX Dockerfiles still use the bookworm runtime and should get the same fix when rebuilt.
- **Worker-only health**: a `SAP_ROLES=worker` container never binds the API or serves `/health`, so the image healthcheck only probes `/health` when `SAP_ROLES` includes `api`; otherwise it exits healthy. CI checks the API health endpoint with `SAP_ROLES=api`.
- **Compose role default**: the Compose `sap-server` service defaults to `SAP_ROLES=api` so a fresh stack starts before a worker credential exists. Workers require an active `SAP_WORKER_KEY` from `POST /v1/admin/worker-keys`; enable `api,worker` or `worker` by overriding `SAP_ROLES` and `SAP_WORKER_KEY`.
- **In-network ports differ from published ports**: Compose publishes model services on `127.0.0.1:8081/8084/8082/8085/8086/8087`, but `sap-server` reaches them by service name on their container ports (`onnx-*:8080`, `vllm-*:8000`, `torch-chatterbox:8000`). The server itself keeps `SAP_AUDIO_DIR=/var/lib/sap/audio` backed by a named volume.
- **Profile layout**: `asr` includes both CPU ONNX models and GPU Qwen3-ASR, `diarization` holds onnx-diarization, `tts` holds the two GPU TTS services, and the GPU services also carry the `gpu` profile. Weights remain host-mounted from `docker/models`; `scripts/fetch-models.sh` still requires manual Hugging Face downloads for the TTS and Chatterbox weights.

## Graceful shutdown (#42)

- **Shared drain deadline**: `Shutdown` broadcasts an optional deadline over a `watch` channel. The main process installs both `ctrl_c` and Unix `SIGTERM` handlers into one `shutdown_signal` future, marks readiness failed immediately (`GET /ready` returns `503 draining` while `/health` stays `200`), then awaits the API server and role workers up to the deadline plus a 5-second release/cleanup window before aborting leftovers.
- **Worker release restores attempts**: `Store::release` returns a claimed work item to `pending` at `available_at = now()` and decrements `attempts`, so a shutdown deadline does not burn a retry. Workers stop claiming as soon as the drain signal is observed and cancel/release an in-flight handler at the deadline. Dropping a handler mid-flight may leave its internal processed-audio quota reservation until the quota TTL expires and is reconciled by another process; the work item lease itself is released immediately.
- **Acknowledged audio boundary**: WebSocket chunks are acknowledged only after the object write, chunk row, and quota commit succeed. On drain, live recording/session/events and conversation sockets receive `{"type":"error","code":"server_shutting_down","fatal":true,"reconnect":true}` and close; any unacknowledged client frame is resent after reconnecting from the durable watermark.
- **Webhook worker**: stops starting new claim rounds on drain but lets the current delivery finish before returning; the main drain wait bounds hung HTTP calls.

## S3 IAM role credentials (issue #30)

- **Ambient credential chain lives in `object_store`**: `AmazonS3Builder` selects static
  keys first, then EKS web identity (`AWS_WEB_IDENTITY_TOKEN_FILE` + `AWS_ROLE_ARN`), ECS
  task role (`AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`), EKS Pod Identity
  (`AWS_CONTAINER_CREDENTIALS_FULL_URI` + `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE`), and
  finally EC2 IMDS (IMDSv2 with optional `AWS_METADATA_ENDPOINT` /
  `AWS_EC2_METADATA_SERVICE_ENDPOINT` override). Credential providers are fetched lazily
  per S3 request with a token cache that refreshes within five minutes of expiry, so
  long multipart uploads refresh credentials between parts without extra code.
- **Environment mapping is explicit rather than `AmazonS3Builder::from_env()`**: reading
  only credential-related `AWS_*` variables guarantees the destination's configured
  endpoint/bucket/region and path-style settings always win over ambient endpoint
  variables such as `AWS_ENDPOINT_URL_S3`, and keeps explicit TOML keys isolated from
  unrelated environment state.
- **Temporary credentials in signed URLs**: presigning resolves the current credential
  provider and includes `X-Amz-Security-Token` alongside `X-Amz-Signature`, so role-based
  temp credentials work for `signed_get_url`.
- **Limit**: `object_store` 0.14's container provider only supports bearer tokens from
  `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE`, not the plain `AWS_CONTAINER_AUTHORIZATION_TOKEN`
  environment variable; ECS task roles (relative URI) and EKS Pod Identity (token file) work.

## Helm chart for Kubernetes/EKS (issue #41)

- **Migration locking is in sqlx 0.9**: the embedded `sqlx::migrate!` run takes a
  Postgres advisory lock from `sqlx-postgres` and checks `_sqlx_migrations`, so several
  API/worker replicas migrating on startup serialize safely. The chart adds a
  `sap migrate` subcommand and a `pre-install,pre-upgrade` hook Job, plus
  `SAP_MIGRATE_ON_START` (`Store::connect_without_migrations`) for deployments that
  want a dedicated migration step; startup migration remains available for GitOps and
  concurrent replicas (covered by `services/sap/tests/migrations.rs`).
- **Helm hook ordering vs. chart-created Secrets**: a `pre-install` hook Job cannot
  reference a Secret created by the same release because normal resources are applied
  after hooks. The migration Job passes `DATABASE_URL` inline from `secrets.data` when
  the chart creates the Secret, and uses `secretKeyRef` when `secrets.existingSecret`
  is configured; the Job is deleted after success.
- **Empty webhook key env is an error, not "unset"**: `Store::connect` treats
  `SAP_WEBHOOK_ENCRYPTION_KEY=""` as an invalid 64-hex key. The chart therefore omits
  empty optional keys from its Secret and uses `optional: true` secret refs so unset
  keys leave the environment variables unset.
- **Model weights are not baked into images**: Kubernetes model pods need a shared
  volume mounted at `/models` (same layout as `docker/models`; EFS/ReadWriteMany PVC on
  EKS). GPU model values request `nvidia.com/gpu` in requests and limits and tolerate
  `nvidia.com/gpu:NoSchedule`; Karpenter GPU `EC2NodeClass`/`NodePool` settings are
  documented in `docs/platform-kubernetes.md`.
- **NetworkPolicy scope**: model Services are always `ClusterIP` and each model pod has
  an ingress NetworkPolicy allowing only same-release `api`/`worker` pods. Policy
  enforcement depends on the cluster CNI (EKS VPC CNI network policy or Cilium);
  `networkPolicy.modelExtraIngress` covers probe/monitoring exceptions.

## Qwen3-TTS vLLM-Omni runtime pin (2026-12-26)

- **vLLM and vLLM-Omni must share the same major.minor release.** `vllm-omni` checks this at import time and imports vLLM internals (for example `vllm.utils.torch_utils.supports_xccl`), so the previous unpinned `vllm>=0.6.0` + bare `vllm-omni` resolved to `vllm 0.35.0` / `vllm-omni 0.20.0`, which cannot import together. `services/vllm-qwen3-tts` now pins `vllm==0.34.0` and `vllm-omni==0.34.0` (the current aligned stable pair; vLLM 0.35 only has an omni `0.35.0rc1` pre-release). `tests/test_runtime_smoke.py` imports the real runtime when the `model` extra is installed, and the Dockerfile runs the same import assertion during image builds.
- **The old `from vllm_omni import LLM` entrypoint does not exist in vLLM-Omni 0.20 or 0.34.** The service now uses `AsyncOmni` with the Qwen3-TTS offline prompt format (`prompt_token_ids` sized by `Qwen3TTSPromptEmbedsBuilder.estimate_prompt_len_from_additional_information`, plus `additional_information` containing `task_type=CustomVoice`, `text`, `language`, `speaker`, `instruct`). Streaming deltas arrive in `multimodal_output["audio"]` (or `model_outputs`) with sample rate in `sr`.
- **Gateway inputs need Qwen-specific translation.** The gateway sends normalized language codes (`en`, `pt-br`, ...), while Qwen3-TTS expects title-case names keyed by `codec_language_id` (`English`, `Portuguese`, ...), and the gateway's generic default voice is `"default"`. The service maps the ten Qwen language codes (unknown -> `Auto`) and maps `"default"` to `DEFAULT_VOICE` (`vivian`). The real CustomVoice checkpoint is `Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice` (the old `Qwen/Qwen3-TTS-1.7B` ID was invalid); preset speakers are `serena`, `vivian`, `uncle_fu`, `ryan`, `aiden`, `ono_anna`, `sohee`, `eric`, `dylan`.
- **Disable FlashInfer sampling in runtime-only images.** vLLM 0.34's default sampler JIT-compiles FlashInfer sampling kernels with `nvcc` on first profile run; that fails without a matching CUDA toolchain (runtime-only containers, or hosts with an older nvcc such as CUDA 12.0 rejecting `--compress-mode=size`). `serve.py` / the Dockerfile set `VLLM_USE_FLASHINFER_SAMPLER=0` so sampling uses vLLM's PyTorch fallback; deployments with a compatible toolchain can override it back to `1`.
- **Triton and TorchInductor need a C/C++ compiler at first request.** The runtime CUDA base image has no `gcc`/`g++`, so stage-0 initialization fails when Triton compiles its CUDA driver helper (`Failed to find C compiler`) and TorchInductor compiles the Qwen code predictor. `services/vllm-qwen3-tts/Dockerfile` installs `gcc`, `g++`, and `libgomp1`.
- **vLLM-Omni's model-registry subprocess needs the plugin entry point.** Standalone `vllm.ModelConfig(...)` without vLLM-wide plugin loading does not see omni HF configs; engine initialization loads the `vllm.general_plugins` entry point (`vllm_omni_register_models_to_vllm`) which registers `Qwen3TTSConfig` and omni model architectures.

## Chatterbox local model API fix (issue #27)

- **`chatterbox-tts` 0.1.1 in the lock had no `chatterbox.mtl_tts`** (only `chatterbox.tts`), so the service's import could never succeed with the locked model extra. Raised the model-extra floor to `chatterbox-tts>=0.1.3` (lock resolves 0.1.7) and excluded `gradio` via `[tool.uv].exclude-dependencies`; without that exclusion chatterbox's demo-UI dependency forced a FastAPI downgrade from 0.168.4 to 0.163.2.
- **Chatterbox's local API is `ChatterboxMultilingualTTS.from_local(ckpt_dir, device)` and `generate(text, language_id=...)`.** `generate()` returns a complete torch waveform tensor (shape `[1, N]`, sample rate on `engine.sr`) and has no `generate_stream`; the service now converts the waveform to 16-bit mono PCM and yields ~50 ms chunks after the 44-byte WAV header. It is chunked HTTP streaming, not token-incremental synthesis. `voice` remains interface parity only; preset conditioning comes from the checkpoint's `conds.pt`.
- **Finetune checkpoint selection is staged-directory driven**: `checkpoint_for(language)` remains the pure preference mapping (including `zh-cmn`/`es-mx-latam` aliases), while `resolve_checkpoint(language)` uses that finetune only when its directory exists under `FINETUNE_PATH` and otherwise falls back to `MODEL_PATH`. One checkpoint is kept loaded at a time (switching language reloads) to avoid keeping multiple 500M checkpoints in VRAM.
- **Language tags passed to the engine must be base codes**: Chatterbox rejects finetune keys such as `es-mx-latam` or `zh-cmn` in `generate(language_id=...)`, so `_engine_language_id()` maps them to `es`/`zh`/`pt`/`hi` before calling the engine.
- **Unverified runtime risk**: PyPI `chatterbox-tts` 0.1.7's `from_local` looks for `t3_mtl23ls_v2.safetensors`/`s3gen.pt` and does not expose upstream master's `t3_model="v3"` selector or single-language-pack filenames (`t3_<lang>.safetensors`, `s3gen_v3.pt`). Baked checkpoint directories must be staged in the package's expected layout; real GPU synthesis with gated V3 weights was not run in this environment.

## Release versioning setup

- **Knope's 0.x bump rules**: a `major` change bumps the minor number of a 0.x package, while `minor` and `patch` both bump its patch number. Feature and fix labels still appear under their proper changelog sections; the version numbers change as described in `docs/releasing.md` until each package reaches 1.0.
- **Shared lockfile regexes are unsafe in Knope**: targeting several packages in `bun.lock` with per-package regexes updated the wrong workspace entry. Bun updates its own lockfile in the release script; each Python service has a separate `uv.lock`, where a narrow regex updates only the project version and avoids unrelated resolver-marker churn from `uv lock`.
- **Release PRs need signed commits**: `main` requires verified commits, so the workflow cannot push a runner-created commit. `scripts/create-release-pr.mjs` commits through GitHub's API, producing a GitHub-signed commit, then opens or updates the pull request.
- **Disallowed actions fail at startup**: this repository restricts Actions to selected actions. A workflow that references an action outside that allowlist (`knope-dev/action`) ends with `startup_failure` and no jobs, even when the action SHA is valid. `knope-dev/action@*` is now in the repository's allowed patterns, alongside the Rust, uv, and Bun setup actions.
- **Release check job needs `--repo`**: the `require-change` job does not run `actions/checkout`, so `gh pr view`/`gh pr diff` fail with "not a git repository" unless given `--repo "$GITHUB_REPOSITORY"`. The job now passes the repository explicitly.
## CI runner cost audit (2026-12-27)

- **Billing exhaustion was driven by stacked-PR CI volume**: the private repo's December runs consumed ~2,119 actual job-minutes, or ~3,100 billed minutes after GitHub's per-job minute rounding, against GitHub Free's $12 included compute (~2,000 x64 Linux minutes). Dec 28 alone used ~1,108 actual job-minutes from two waves of merging `main` into ~40 PR branches. `ci.yml` had no concurrency cancellation, ran every job for every PR regardless of paths, and four sub-minute jobs (Python services x3, Client SDK React, Server SDK) each bill a full rounded minute. The Platform job is ~68% of successful-CI usage (avg 7.6 actual / 8.2 billed min); cache storage is 8.68 GB of the 10 GB limit, and one Playwright cache miss added 18 min to a run.
- **ARM runner constraints**: GitHub-hosted private standard `ubuntu-24.04-arm` (2-core/8GB) is $0.005/min vs $0.006 x64 (~17% cheaper, or $12 covers 2,400 ARM minutes vs 2,000 x64). The arm64 sherpa-onnx release asset is `sherpa-onnx-v2.0.4-linux-aarch64-shared-cpu-lib.tar.bz2` (same lib layout as x64); `pgvector/pgvector:pg16` and `chrislusf/seaweedfs:4.59` are multiarch; Playwright 1.66 supports Ubuntu 24.04 arm64. Cache keys must include `${{ runner.arch }}` because `runner.os` is `Linux` for both architectures; Cargo cache bumped to v3 to avoid restoring x64 `target/`. Blacksmith's free 3,000 min/month is org-only (not personal accounts); Ubicloud offers 1,250 free min/month with a card.

## Public repo ARM CI notes (2026-12-28)

- **Platform stays on x64**: Candle 0.11.1 pulls `gemm-f16`/`gemm-common` 0.19.0, whose AArch64 FP16 inline assembly fails to assemble on GitHub's `ubuntu-24.04-arm` runner (`instruction requires: fullfp16`). Keep the Platform job on `ubuntu-latest` x64; the other CI jobs and server-image/Helm/model-scout jobs run on `ubuntu-24.04-arm`. The Candle/cluster PR stack (#80/#87) exercises this dependency.
- **Knope release workflows stay on x64**: `knope-dev/action@v2.1.2` downloads only `*x86_64*linux*` binaries; keep `prepare-release.yml` and `release-check.yml` on `ubuntu-latest` until the action supports arm64.
- **Public repo changes**: GitHub-hosted standard runners are free/unlimited and are 4-core/16GB; cache keys now include `runner.arch` and old x64 caches were removed; `ci.yml` cancels superseded runs per ref via `concurrency`, and checkouts disable persisted credentials. Release-check now passes `--repo` to `gh` so it also works without a checkout.
