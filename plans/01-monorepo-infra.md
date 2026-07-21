# Phase 01: Monorepo, Infrastructure, Project Scaffolding

**Goal**: Stand up the monorepo workspace, shared crates, infra stubs, and tooling. Everything compiles and lints; CI green.

**Dependencies**: None (Phase 1 starts from scratch)

**Estimated time**: 4-6 hours (all tasks atomic, parallelizable within constraints)

## Monorepo Structure (this phase establishes):

```
/home/sam/repos/sap/
├── Cargo.toml                 # [workspace] virtual manifest, members=crates/* services/*, exclude services/asr-primary
├── Cargo.lock
├── package.json               # bun workspace root: workspaces=[services/* admin/* packages/*]
├── bun.lockb
├── turbo.json                 # build/dev/test/lint/typecheck tasks
├── oxlint.json
├── rust-toolchain.toml        # stable, edition 2024
├── .gitignore                 # target/, node_modules/, docker/models/, .env
├── plans/                     # phase plan files (this file + others)
├── crates/
│   ├── sap-core/              # config, errors, domain types (JobId, Segment, TranscriptResult...)
│   ├── sap-redis/             # stream defs, consumer loop, fan-in HSETNX, pub/sub bridge
│   ├── sap-audio/             # audio IO (wav read/write), VAD wrapper (earshot), denoise wrapper
│   ├── sap-model/             # HTTP client traits + impls for ASR/diarization
│   ├── sap-queue/             # queue name constants, message schemas (serde)
│   └── sap-testutil/          # shared fixtures, fake redis, wav generators (publish=false)
├── services/
│   ├── gateway/
│   ├── preprocess-worker/
│   ├── diarize-worker/
│   ├── transcribe-worker/
│   ├── align-merge-worker/
│   ├── escalate-reconcile-worker/
│   ├── speaker-label-worker/
│   ├── finalize-worker/
│   ├── asr-secondary/
│   ├── asr-tertiary/
│   ├── asr-primary/            # Python (vLLM) — NOT a Cargo/bun member
│   └── diarization/            # Python diarization service — NOT a Cargo/bun member
├── admin/                      # Next.js (later, Phase 09)
├── packages/                   # shared JS packages (later phases)
├── docker/
│   ├── docker-compose.yml
│   ├── docker-stack.yml
│   ├── config/
│   └── models/                # gitignored
├── migrations/
│   ├── 001_pgvector.sql
│   └── 002_sap_schema.sql
├── scripts/
│   └── fetch-models.sh
└── docs/
```

---

## Task Dependency Graph

```
T1 (Cargo workspace)
 │
 ├──> T2 (sap-core) ──> T7 (sap-testutil depends on core types)
 ├──> T3 (sap-queue) ──> T7
 ├──> T4 (sap-redis depends on sap-core + sap-queue) ──> T7
 ├──> T5 (sap-audio) ──> T7
 ├──> T6 (sap-model depends on sap-core types) ──> T7
 │
 ├──> T8 (Bun+Turborepo — independent of Rust crates)
 ├──> T9 (Migrations — independent)
 ├──> T10 (Docker Compose — independent)
 └──> T11 (CI — depends on T1-T10 all passing)
```

T2, T3, T5 are parallelizable after T1.
T4 depends on T2 + T3 (needs types + queue names).
T6 depends on T2 (needs domain types).
T7 depends on T2 + T3 + T4 + T5 + T6 (needs all crate APIs to build fakes).
T8, T9, T10 are fully independent of each other and of all Rust tasks.

---

## Detailed Tasks

### Task 1: Root Cargo workspace + toolchain

**WHERE**: `Cargo.toml` (project root), `rust-toolchain.toml`, `.gitignore`

**HOW**:

Create `/home/sam/repos/sap/Cargo.toml` as a virtual workspace manifest:

```toml
[workspace]
resolver = "2"
members = [
    "crates/*",
    "services/*",
]
exclude = [
    "services/asr-primary",
    "services/diarization",
]

[workspace.dependencies]
# Async runtime
tokio = { version = "1", features = ["full"] }

# Redis client
redis = { version = "0.25", features = ["tokio-comp", "aio", "streams", "connection-manager"] }

# HTTP server
axum = { version = "0.7" }

# Serialization
serde = { version = "1", features = ["derive"] }
serde_json = "1"

# Audio
sherpa-onnx = "0.1"
hound = "3"

# Error handling
anyhow = "1"
thiserror = "1"

# Observability
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "json"] }

# Domain primitives
uuid = { version = "1", features = ["v4", "serde"] }
chrono = { version = "0.4", features = ["serde"] }

# HTTP client
reqwest = { version = "0.12", features = ["json", "rustls-tls"], default-features = false }

# Testing
wiremock = "0.6"
tokio-test = "0.4"

# Config
figment = { version = "0.10", features = ["env", "toml"] }

# VAD
earshot = "0.1"

[workspace.lints.rust]
unsafe_code = "deny"
missing_docs = "warn"
unused_crate_dependencies = "warn"

[workspace.lints.clippy]
all = "warn"
pedantic = "warn"
nursery = "warn"
cargo = "warn"

[profile.release]
opt-level = 3
lto = true
codegen-units = 1
panic = "abort"
```

Create `/home/sam/repos/sap/rust-toolchain.toml`:

```toml
[toolchain]
channel = "stable"
components = ["rustfmt", "clippy", "rust-analyzer"]
profile = "default"
```

Create `/home/sam/repos/sap/.gitignore`:

```
# Rust
target/
.rs.bk
*.pdb

# Node / Bun
node_modules/
dist/
.turbo/

# Environment
.env
.env.local
.env.*.local

# Docker
docker/models/

# OS
.DS_Store
Thumbs.db

# IDE
.idea/
.vscode/
*.swp
*.swo
*~

# Python (asr-primary, diarization)
__pycache__/
*.pyc
.venv/
venv/

# Logs
*.log
```

**Category**: `quick` | **Skills**: [`programming`]

**Verify**:
```bash
cargo metadata --no-deps    # succeeds
cargo metadata --no-deps --format-version 1 | jq '.workspace_members'  # empty list (no member crates yet)
rustup show                 # shows stable toolchain active in this directory
cat .gitignore | grep target  # confirms target/ ignored
```

---

### Task 2: Shared crate: sap-core

**WHERE**:
- `crates/sap-core/Cargo.toml`
- `crates/sap-core/src/lib.rs`
- `crates/sap-core/src/config.rs`
- `crates/sap-core/src/error.rs`
- `crates/sap-core/src/types.rs`

**HOW**:

**Step 2a**: Create the crate skeleton

```bash
mkdir -p crates/sap-core/src
```

**Step 2b**: `crates/sap-core/Cargo.toml`:

```toml
[package]
name = "sap-core"
version = "0.1.0"
edition = "2024"
description = "Shared domain types, configuration, and error types for SAP audio pipeline"

[dependencies]
serde.workspace = true
serde_json.workspace = true
thiserror.workspace = true
uuid.workspace = true
chrono.workspace = true
figment.workspace = true

[dev-dependencies]
serde_json.workspace = true
```

**Step 2c**: `crates/sap-core/src/lib.rs`:

```rust
//! Shared domain types, configuration, and error types for the SAP audio pipeline.
//!
//! This crate defines the canonical data model used across all services:
//! - [`types`]: Domain types (JobId, Segment, TranscriptResult, etc.)
//! - [`config`]: Application configuration loaded from files and environment
//! - [`error`]: Unified error type covering all pipeline failure modes

pub mod config;
pub mod error;
pub mod types;
```

**Step 2d**: `crates/sap-core/src/config.rs` — Application configuration using figment for layered config (file + env). Fields: `redis_url` (required), `postgres_url`, `shared_volume_path`, `max_http_wait_seconds` (default 120), `escalation_threshold` (default 0.05), `qa_flag_threshold` (default 0.70), `rag_cache_ttl_seconds` (default 3600). All have sensible defaults. `SapConfig::load()` merges `sap.toml` + `SAP_` prefixed env vars. Include unit tests for default values and full override.

**Step 2e**: `crates/sap-core/src/error.rs` — `SapError` enum (thiserror) with variants: `InvalidAudio(String)`, `StageFailed { stage, reason }`, `RedisError(#[from] redis::RedisError)`, `ModelError { model, detail }`, `WebhookError { url, detail }`, `SpeakerNotFound(String)`, `SerdeError(#[from] serde_json::Error)`, `IoError(#[from] std::io::Error)`, `JobNotFound(Uuid)`, `InvalidStateTransition { job_id, from, to }`. Type alias `SapResult<T> = Result<T, SapError>`.

**Step 2f**: `crates/sap-core/src/types.rs` — Domain types matching PRD §7 contract. All types derive Debug, Clone, Serialize, Deserialize, PartialEq:

- `JobId(Uuid)` — newtype with `new()`, `Default`, `Display`, `From<Uuid>` impls
- `SpeakerCluster { cluster_id: String, label: Option<String>, confidence: Option<f64> }`
- `Hypothesis { model: String, text: String, confidence: f64 }`
- `Segment { start: f64, end: f64, speaker: SpeakerCluster, language: String, text: String, confidence: f64, escalated: bool, agreement_score: Option<f64>, flagged_for_review: bool, hypotheses: Option<Vec<Hypothesis>> }`
- `TranscriptResult { job_id: JobId, segments: Vec<Segment>, dominant_language: Option<String>, duration_seconds: f64, completed_at: DateTime<Utc> }`
- `TranscriptionRequest { audio_path: String, num_speakers: Option<u32>, keyterms: Option<Vec<String>>, language: Option<String>, webhook_url: Option<String> }`
- `JobStatus` enum: Pending, Preprocessing, Diarizing, Transcribing, Aligning, Escalating, Labeling, Finalizing, Completed, Failed — with `is_terminal()` and `is_active()` methods and `Display` impl

Include serde round-trip tests for Segment (full + minimal), TranscriptionRequest, JobId, JobStatus display + terminal checks.

**Category**: `ultrabrain` | **Skills**: [`programming`]

**Verify**:
```bash
cargo test -p sap-core
# Expected ~8 tests pass: config defaults, config override, segment round-trip (full), 
# segment round-trip (minimal), transcription request round-trip, JobStatus display,
# JobStatus terminal checks, JobId serde
cargo doc -p sap-core --no-deps
```

---

### Task 3: Shared crate: sap-queue

**WHERE**:
- `crates/sap-queue/Cargo.toml`
- `crates/sap-queue/src/lib.rs`
- `crates/sap-queue/src/streams.rs`
- `crates/sap-queue/src/messages.rs`

**HOW**:

**Step 3a**: Create skeleton: `mkdir -p crates/sap-queue/src`

**Step 3b**: `crates/sap-queue/Cargo.toml` — depends on `sap-core`, `serde`, `serde_json`, `uuid` (all workspace).

**Step 3c**: `crates/sap-queue/src/streams.rs` — String constants for all Redis Stream keys:
- `Q_PREPROCESS = "q:preprocess"`
- `Q_DIARIZE = "q:diarize"`
- `Q_TRANSCRIBE_PRIMARY = "q:transcribe-primary"`
- `Q_ALIGN_MERGE = "q:align-merge"`
- `Q_ESCALATE_RECONCILE = "q:escalate-reconcile"`
- `Q_SPEAKER_LABEL = "q:speaker-label"`
- `Q_FINALIZE = "q:finalize"`
- `Q_ENROLLMENT_UPDATE = "q:enrollment-update"`
- `Q_DEAD_LETTER = "q:dead-letter"`
- `ALL_STAGE_QUEUES: &[&str]` containing all 7 processing stage queues
- Include unit tests verifying stable string values and complete ALL_STAGE_QUEUES list.

**Step 3d**: `crates/sap-queue/src/messages.rs` — Typed message structs (all derive Debug, Clone, Serialize, Deserialize, PartialEq, Eq where applicable):

- `PreprocessMessage { job_id: JobId, audio_path: String }`
- `DiarizeMessage { job_id: JobId, audio_path: String, num_speakers: Option<u32> }`
- `TranscribeMessage { job_id: JobId, audio_path: String, keyterms: Option<Vec<String>> }`
- `AlignMergeMessage { job_id: JobId }`
- `EscalateReconcileMessage { job_id: JobId, escalation_width: u8, escalation_threshold: Option<f64>, qa_flag_threshold: Option<f64> }`
- `SpeakerSource` enum: `Enrollments`, `External(String)` (rename_all = "snake_case")
- `SpeakerLabelMessage { job_id: JobId, speaker_source: Option<SpeakerSource> }`
- `FinalizeMessage { job_id: JobId, webhook_url: Option<String> }`
- `EnrollmentUpdateMessage { job_id: JobId, speaker_id: String, segment_audio_path: String, confidence: f64 }`

Include serde round-trip tests for EVERY message type (~9 tests total, plus a test for FinalizeMessage with webhook_url=None).

**Category**: `unspecified-high` | **Skills**: [`programming`]

**Verify**: `cargo test -p sap-queue` — all message types round-trip; stream names stable.

---

### Task 4: Shared crate: sap-redis

**WHERE**:
- `crates/sap-redis/Cargo.toml`
- `crates/sap-redis/src/lib.rs`, `consumer.rs`, `producer.rs`, `fanin.rs`, `pubsub.rs`, `job_state.rs`

**HOW** (TDD — write tests FIRST using real Redis on localhost:6379):

**Step 4a**: Create skeleton: `mkdir -p crates/sap-redis/src`

**Step 4b**: `crates/sap-redis/Cargo.toml` — depends on `sap-core`, `sap-queue`, `redis`, `serde`, `serde_json`, `uuid`, `chrono`, `tokio`, `tracing` (all workspace). Dev-deps: `tokio-test`.

**Step 4c**: `consumer.rs` — `StreamConsumer` wrapping `redis::aio::ConnectionManager`:
- Constructor: `new(conn, stream_key, group, consumer_name)` — creates consumer group via XGROUP CREATE MKSTREAM, ignores BUSYGROUP error
- `next_message(&mut self, block_ms: u64) -> RedisResult<Option<StreamReadReply>>` — XREADGROUP with `>` for new messages, blocking
- `ack_message(&mut self, id: &str) -> RedisResult<()>` — XACK after downstream op succeeds
- `claim_pending(&mut self, min_idle: Duration) -> RedisResult<StreamClaimReply>` — recover from crashed peers
- `pending_count(&mut self) -> RedisResult<usize>` — PEL size monitoring

**Step 4d**: `producer.rs` — `StreamProducer`:
- `new(conn: ConnectionManager) -> Self`
- `enqueue<T: Serialize>(&mut self, stream_key: &str, payload: &T) -> RedisResult<String>` — XADD with MAXLEN ~10000, JSON serializes payload into `data` field

**Step 4e**: `fanin.rs` — `FanInGate` for exactly-once multi-model fan-in:
- `new(conn: ConnectionManager) -> Self` — creates internal `StreamProducer`
- `check_and_enqueue(&mut self, job_id, stage, required_stages: &[&str], downstream_key) -> RedisResult<bool>` — HSETNX `job:{id}` with `{stage}_done` key; if all required stages done, enqueues `AlignMergeMessage` downstream. Returns true if triggered.
- Critical invariant: duplicate HSETNX calls for same stage are no-ops (test this)

**Step 4f**: `pubsub.rs` — `CompletionBridge` for sync gateway result delivery:
- `new(conn: ConnectionManager) -> Self`
- `publish_completion(&mut self, job_id, result: &TranscriptResult) -> RedisResult<()>` — PUBLISH on `job:{id}:complete`
- `wait_for_completion(&mut self, job_id, wait_timeout: Duration) -> RedisResult<Option<TranscriptResult>>` — SUBSCRIBE to channel, block with timeout, deserialize result. Uses separate async pubsub connection (SUBSCRIBE puts connection in push mode).

**Step 4g**: `job_state.rs` — `JobState` typed access to `job:{id}` hash:
- `new(conn: ConnectionManager) -> Self`
- `get_status(&mut self, job_id) -> RedisResult<Option<JobStatus>>`
- `set_status(&mut self, job_id, status: &JobStatus) -> RedisResult<()>`
- `get_segments(&mut self, job_id) -> RedisResult<Vec<Segment>>`
- `append_segments(&mut self, job_id, new_segments: &[Segment]) -> RedisResult<()>` — merges with existing
- `set_result(&mut self, job_id, result: &TranscriptResult) -> RedisResult<()>`
- `get_result(&mut self, job_id) -> RedisResult<Option<TranscriptResult>>`

**Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]

**Verify** (start Redis first via T10 or `docker run -d -p 6379:6379 redis:7-alpine`):
```bash
cargo test -p sap-redis
# Expected 12+ tests:
# Consumer: group creation, produce+consume, ack prevents re-delivery, pending count
# Producer: enqueue+consume round-trip
# FanIn: first stage doesn't trigger, last stage triggers exactly once, duplicate stage ignored
# PubSub: publish+receive, wait timeout
# JobState: set/get status, append/get segments
# Key invariants: exactly-one fan-in enqueue, ack prevents duplicate, pub/sub delivery
```

---

### Task 5: Shared crate: sap-audio

**WHERE**:
- `crates/sap-audio/Cargo.toml`
- `crates/sap-audio/src/lib.rs`, `io.rs`, `vad.rs`, `denoise.rs`

**HOW** (TDD with synthetic WAV fixtures):

**Step 5a**: `mkdir -p crates/sap-audio/src`

**Step 5b**: `crates/sap-audio/Cargo.toml` — depends on `hound`, `earshot`, `sap-core`, `thiserror`, `tracing` (all workspace).

**Step 5c**: `io.rs` — Audio I/O utilities:
- `AudioData { sample_rate: u32, samples: Vec<f32>, channels: u16 }` with `duration_seconds()` method
- `read_audio(path) -> Result<AudioData, hound::Error>` — reads WAV, converts to mono f32 samples, handles 16-bit PCM and 32-bit float
- `write_wav(path, samples: &[f32], sample_rate: u32) -> Result<(), hound::Error>` — writes 16-bit PCM mono WAV
- `write_segment(path, audio: &AudioData, start_sample, end_sample) -> Result<(), hound::Error>` — slices and writes
- `generate_sine_wave(freq: f32, sample_rate: u32, duration_secs: f32) -> Vec<f32>` — test fixture generator
- `generate_silence(sample_rate: u32, duration_secs: f32) -> Vec<f32>` — test fixture generator
- Tests: write/read round-trip with sine wave, generate_silence length, generate_sine_wave length

**Step 5d**: `vad.rs` — VAD wrapper:
- `SpeechSegment { start: f64, end: f64 }`
- `VadDetector::new(sample_rate: u32) -> Self`
- `detect_speech(&self, audio: &AudioData) -> Vec<SpeechSegment>` — uses energy-based VAD with configurable thresholds (RMS energy per 20ms frame, energy threshold 0.01, min speech 100ms, min silence 200ms). Merges adjacent speech frames into segments.
- Tests: silence produces no segments, loud tone produces segments covering most of audio, speech-silence-speech pattern produces at least 2 segments

**Step 5e**: `denoise.rs` — Denoising trait:
- `trait Denoiser: Send + Sync { fn denoise(&self, samples: &[f32]) -> Vec<f32>; }`
- `NoopDenoiser` — passes samples through unchanged
- `SherpaDenoiser` — stub with `unimplemented!()` for future sherpa-onnx integration
- Tests: noop passthrough, empty input, trait object safety

**Category**: `unspecified-high` | **Skills**: [`programming`]

**Verify**: `cargo test -p sap-audio` — 9 tests pass (io: 3, vad: 3, denoise: 3)

---

### Task 6: Shared crate: sap-model

**WHERE**:
- `crates/sap-model/Cargo.toml`
- `crates/sap-model/src/lib.rs`, `asr_primary.rs`, `asr_secondary.rs`, `asr_tertiary.rs`, `diarization.rs`

**HOW** (TDD with wiremock):

**Step 6a**: `mkdir -p crates/sap-model/src`

**Step 6b**: `crates/sap-model/Cargo.toml` — depends on `sap-core`, `reqwest`, `serde`, `serde_json`, `thiserror`, `async-trait` ("0.1"). Dev-deps: `wiremock`, `tokio`.

**Step 6c**: `asr_primary.rs`:
- `PrimaryTranscriptResult { text: String, tokens: Vec<Token>, language: String, confidence: f64 }`
- `Token { text: String, confidence: f64, start: f64, end: f64 }`
- `#[async_trait] trait AsrPrimaryClient: Send + Sync` with `async fn transcribe(&self, audio_bytes: &[u8], keyterms: Option<&[String]>) -> Result<PrimaryTranscriptResult, String>`
- `HttpAsrPrimaryClient { client: reqwest::Client, base_url: String }` — POSTs multipart form with `audio` part and optional `keyterms` text field
- Wiremock tests: success (200 with JSON body), server error (500)

**Step 6d**: `asr_secondary.rs`:
- `SecondaryTranscriptResult { text: String, confidence: f64, language: String }`
- `#[async_trait] trait AsrSecondaryClient: Send + Sync` with `async fn transcribe_segment(&self, audio_bytes: &[u8], language_hint: &str) -> Result<SecondaryTranscriptResult, String>`
- `HttpAsrSecondaryClient` — multipart POST with `audio` and `language` fields
- Wiremock test: success

**Step 6e**: `asr_tertiary.rs`:
- Re-uses `SecondaryTranscriptResult` from `asr_secondary`
- `#[async_trait] trait AsrTertiaryClient: Send + Sync` — same shape as secondary but separate trait (allows different impls)
- `HttpAsrTertiaryClient` — multipart POST
- Wiremock test: success

**Step 6f**: `diarization.rs`:
- `DiarizationTurn { start: f64, end: f64, speaker_label: String }`
- `#[async_trait] trait DiarizationClient: Send + Sync` with `async fn diarize(&self, audio_bytes: &[u8], num_speakers: Option<u32>) -> Result<Vec<DiarizationTurn>, String>`
- `HttpDiarizationClient` — multipart POST with `audio` and optional `num_speakers`
- Wiremock tests: success with 2 speakers, auto-detect (num_speakers=None)

**Category**: `unspecified-high` | **Skills**: [`programming`]

**Verify**: `cargo test -p sap-model` — 6 tests pass (primary: 2, secondary: 1, tertiary: 1, diarization: 2)

---

### Task 7: Shared crate: sap-testutil

**WHERE**:
- `crates/sap-testutil/Cargo.toml` (publish=false)
- `crates/sap-testutil/src/lib.rs`, `wav.rs`, `fake_redis.rs`

**HOW**:

**Step 7a**: `mkdir -p crates/sap-testutil/src`

**Step 7b**: `crates/sap-testutil/Cargo.toml` — `publish = false`. Depends on `sap-core`, `sap-audio`, `hound`, `uuid`, `serde`, `serde_json`, `tokio` (all workspace).

**Step 7c**: `wav.rs` — Synthetic WAV generators returning `Vec<u8>`:
- `generate_silence_wav(duration_secs: f32) -> Vec<u8>` — 16kHz mono silence
- `generate_tone_wav(freq: f32, duration_secs: f32) -> Vec<u8>` — 16kHz mono sine wave
- `generate_speech_like_wav(duration_secs: f32) -> Vec<u8>` — alternating 0.3s noise bursts (mixed 200Hz+400Hz tones) and 0.2s silence gaps
- Tests: each generator produces valid WAV, speech-like WAV has both non-zero and zero regions

**Step 7d**: `fake_redis.rs` — In-memory fake Redis for unit testing:
- `FakeRedisClient` with `streams: Mutex<HashMap<String, Vec<(String, String)>>>`, `hashes: Mutex<HashMap<String, HashMap<String, String>>>`, `next_id: Mutex<u64>`
- `enqueue<T: Serialize>(stream_key, payload) -> Result<String, String>` — auto-increment ID
- `read_next(stream_key) -> Option<(String, String)>` — FIFO pop
- `hset(key, field, value) -> Result<(), String>`
- `hget(key, field) -> Option<String>`
- `get_job_status(job_id) -> Option<String>`
- `set_job_status(job_id, status) -> Result<(), String>`
- `stream_len(stream_key) -> usize`
- Tests: enqueue+read, read empty, hset+hget, job status accessors, FIFO ordering, stream length

**Category**: `quick` | **Skills**: [`programming`]

**Verify**: `cargo test -p sap-testutil` — 9 tests pass (wav: 3, fake_redis: 6)

---

### Task 8: Bun + Turborepo root + per-service package.json wrappers

**WHERE**:
- `package.json` (root)
- `turbo.json`
- `oxlint.json`
- `services/gateway/package.json`
- `services/preprocess-worker/package.json`
- `services/diarize-worker/package.json`
- `services/transcribe-worker/package.json`
- `services/align-merge-worker/package.json`
- `services/escalate-reconcile-worker/package.json`
- `services/speaker-label-worker/package.json`
- `services/finalize-worker/package.json`
- `services/asr-secondary/package.json`
- `services/asr-tertiary/package.json`

**HOW**:

**Step 8a**: Create service directories:
```bash
mkdir -p services/{gateway,preprocess-worker,diarize-worker,transcribe-worker,align-merge-worker,escalate-reconcile-worker,speaker-label-worker,finalize-worker,asr-secondary,asr-tertiary}
```

**Step 8b**: Root `package.json`:
```json
{
  "name": "sap",
  "private": true,
  "workspaces": ["services/*", "crates/*", "admin/*", "packages/*"],
  "scripts": {
    "dev": "turbo dev",
    "build": "turbo build",
    "test": "turbo test",
    "lint": "turbo lint",
    "typecheck": "turbo typecheck",
    "format": "turbo format",
    "clean": "turbo clean"
  },
  "devDependencies": {
    "turbo": "^2.0.0",
    "oxlint": "^0.9.0"
  }
}
```

**Step 8c**: `turbo.json`:
```json
{
  "$schema": "https://turbo.build/schema.json",
  "tasks": {
    "build": {
      "dependsOn": ["^build"],
      "outputs": ["target/debug/**", "target/release/**", "dist/**"],
      "inputs": ["src/**", "Cargo.toml", "Cargo.lock"]
    },
    "test": {
      "dependsOn": ["build"],
      "inputs": ["src/**", "tests/**", "Cargo.toml"]
    },
    "typecheck": {
      "dependsOn": ["^build"],
      "inputs": ["src/**", "Cargo.toml"]
    },
    "lint": {
      "inputs": ["src/**", "Cargo.toml", "oxlint.json"]
    },
    "format": {
      "inputs": ["src/**", "Cargo.toml"]
    },
    "dev": {
      "cache": false,
      "persistent": true
    },
    "clean": {
      "cache": false
    }
  }
}
```

**Step 8d**: `oxlint.json`:
```json
{
  "$schema": "./node_modules/oxlint/configuration_schema.json",
  "plugins": ["typescript", "import", "unicorn", "react"],
  "rules": {
    "typescript/no-explicit-any": "error",
    "typescript/consistent-type-imports": "error",
    "import/no-default-export": "warn"
  }
}
```

**Step 8e**: Per-service `package.json` (identical pattern, change name and cargo package):

Template (`services/{SERVICE_NAME}/package.json`):
```json
{
  "name": "@sap/{SERVICE_NAME}",
  "private": true,
  "scripts": {
    "build": "cargo build -p {CARGO_PKG}",
    "test": "cargo test -p {CARGO_PKG}",
    "typecheck": "cargo check -p {CARGO_PKG}",
    "lint": "cargo clippy -p {CARGO_PKG} -- -D warnings",
    "format": "cargo fmt --check -p {CARGO_PKG}",
    "dev": "cargo watch -x 'run -p {CARGO_PKG}'",
    "clean": "cargo clean -p {CARGO_PKG}"
  }
}
```

Service name to cargo package mapping:
- gateway → gateway
- preprocess-worker → preprocess-worker
- diarize-worker → diarize-worker
- transcribe-worker → transcribe-worker
- align-merge-worker → align-merge-worker
- escalate-reconcile-worker → escalate-reconcile-worker
- speaker-label-worker → speaker-label-worker
- finalize-worker → finalize-worker
- asr-secondary → asr-secondary
- asr-tertiary → asr-tertiary

**Category**: `quick` | **Skills**: [`programming`]

**Verify**:
```bash
bun install                              # creates bun.lockb, installs turbo + oxlint
turbo typecheck 2>&1 | head -20          # turbo pipeline executes (expected: "no tasks" or cargo-check warnings since service crates not created yet)
bun run typecheck                        # same via bun
ls node_modules/.bin/turbo               # turbo binary installed
```

---

### Task 9: Postgres migrations scaffolding

**WHERE**:
- `migrations/001_pgvector.sql`
- `migrations/002_sap_schema.sql`

**HOW**:

**Step 9a**: `mkdir -p migrations/`

**Step 9b**: `migrations/001_pgvector.sql`:
```sql
-- Enable pgvector extension for speaker embedding similarity search
CREATE EXTENSION IF NOT EXISTS vector;

-- Enable uuid-ossp for UUID generation
CREATE EXTENSION IF NOT EXISTS "uuid-ossp";

-- Verify extensions loaded
SELECT extname, extversion FROM pg_extension WHERE extname IN ('vector', 'uuid-ossp');
```

**Step 9c**: `migrations/002_sap_schema.sql` — Core SAP schema wrapped in a transaction (BEGIN/COMMIT):

Tables to create:

1. **`jobs`** — Tracks every transcription job:
   - `job_id UUID PRIMARY KEY DEFAULT uuid_generate_v4()`
   - `status VARCHAR(32) NOT NULL DEFAULT 'pending'`
   - `request_json JSONB NOT NULL`
   - `webhook_url TEXT`
   - `created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()`
   - `completed_at TIMESTAMPTZ`
   - `error_message TEXT`
   - `result_json JSONB`
   - INDEX on `status` for filtering active/completed/failed jobs
   - INDEX on `created_at DESC` for recent job queries

2. **`job_stages`** — Per-stage progress for each job:
   - `job_id UUID REFERENCES jobs(job_id) ON DELETE CASCADE`
   - `stage_name VARCHAR(64) NOT NULL`
   - `status VARCHAR(32) NOT NULL DEFAULT 'pending'`
   - `started_at TIMESTAMPTZ`
   - `completed_at TIMESTAMPTZ`
   - `attempt_count INT DEFAULT 0`
   - `error_message TEXT`
   - PRIMARY KEY `(job_id, stage_name)`
   - INDEX on `stage_name` for monitoring stage-level throughput

3. **`speaker_enrollments`** — Speaker identity registry:
   - `speaker_id UUID PRIMARY KEY DEFAULT uuid_generate_v4()`
   - `user_id VARCHAR(256) NOT NULL`
   - `display_name VARCHAR(256)`
   - `created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()`
   - UNIQUE INDEX on `user_id`

4. **`speaker_samples`** — Voice embedding samples for each enrolled speaker:
   - `sample_id UUID PRIMARY KEY DEFAULT uuid_generate_v4()`
   - `speaker_id UUID REFERENCES speaker_enrollments(speaker_id) ON DELETE CASCADE`
   - `embedding vector(512)` — pgvector column for cosine similarity search
   - `audio_path TEXT NOT NULL`
   - `confidence FLOAT`
   - `created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()`
   - INDEX on `speaker_id`
   - IVFFlat INDEX on `embedding vector_cosine_ops` for ANN search

5. **`service_config`** — Dynamic configuration key-value store:
   - `key VARCHAR(128) PRIMARY KEY`
   - `value JSONB NOT NULL`
   - `updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()`

**Category**: `unspecified-high` | **Skills**: [`programming`, `security-review`]

**Verify** (after `docker compose up -d postgres` from T10):
```bash
psql -h localhost -U sap -d sap \
  -f migrations/001_pgvector.sql \
  -f migrations/002_sap_schema.sql

psql -h localhost -U sap -d sap -c "\dt"
# Expected: jobs, job_stages, speaker_enrollments, speaker_samples, service_config

psql -h localhost -U sap -d sap -c "\d+ speaker_samples"
# Expected: vector(512) column visible

psql -h localhost -U sap -d sap -c "SELECT extname FROM pg_extension;"
# Expected: vector, uuid-ossp
```

---

### Task 10: Infra stubs — docker-compose for redis + postgres

**WHERE**:
- `docker/docker-compose.yml`
- `docker/config/.gitkeep`
- `docker/models/.gitkeep`

**HOW**:

**Step 10a**: Create directories:
```bash
mkdir -p docker/config docker/models
touch docker/config/.gitkeep docker/models/.gitkeep
```

**Step 10b**: `docker/docker-compose.yml`:

```yaml
version: "3.8"

services:
  redis:
    image: redis:7-alpine
    container_name: sap-redis
    ports:
      - "6379:6379"
    volumes:
      - redis_data:/data
    healthcheck:
      test: ["CMD", "redis-cli", "ping"]
      interval: 5s
      timeout: 3s
      retries: 5
    restart: unless-stopped

  postgres:
    image: pgvector/pgvector:pg16
    container_name: sap-postgres
    environment:
      POSTGRES_DB: sap
      POSTGRES_USER: sap
      POSTGRES_PASSWORD: sap_dev
    ports:
      - "5432:5432"
    volumes:
      - pg_data:/var/lib/postgresql/data
      - ../migrations:/docker-entrypoint-initdb.d
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U sap -d sap"]
      interval: 5s
      timeout: 3s
      retries: 5
    restart: unless-stopped

volumes:
  redis_data:
  pg_data:
  sap_audio:
    driver: local
    driver_opts:
      type: none
      o: bind
      device: /tmp/sap-audio
```

**Step 10c**: Create the shared audio volume directory:
```bash
mkdir -p /tmp/sap-audio
```

**Step 10d**: `docker/docker-stack.yml` — placeholder for future swarm deployment (empty or minimal reference to compose file).

**Category**: `quick` | **Skills**: [`programming`]

**Verify**:
```bash
docker compose -f docker/docker-compose.yml up -d
docker compose -f docker/docker-compose.yml ps
# Expected: sap-redis (healthy), sap-postgres (healthy)

redis-cli ping
# Expected: PONG

psql -h localhost -U sap -d sap -c "SELECT 1"
# Expected: 1

# Verify migrations applied (tables exist)
psql -h localhost -U sap -d sap -c "\dt"

docker compose -f docker/docker-compose.yml down
```

---

### Task 11: CI config

**WHERE**: `.github/workflows/ci.yml`

**HOW**:

**Step 11a**: `mkdir -p .github/workflows`

**Step 11b**: `.github/workflows/ci.yml`:

```yaml
name: CI

on:
  push:
    branches: [main]
  pull_request:
    branches: [main]

env:
  CARGO_TERM_COLOR: always
  RUST_BACKTRACE: 1

jobs:
  rust:
    name: Rust (test + lint + fmt)
    runs-on: ubuntu-latest

    services:
      redis:
        image: redis:7-alpine
        ports: ["6379:6379"]
        options: >-
          --health-cmd "redis-cli ping"
          --health-interval 5s
          --health-timeout 3s
          --health-retries 5

      postgres:
        image: pgvector/pgvector:pg16
        env:
          POSTGRES_DB: sap
          POSTGRES_USER: sap
          POSTGRES_PASSWORD: sap_test
        ports: ["5432:5432"]
        options: >-
          --health-cmd pg_isready
          --health-interval 5s
          --health-timeout 3s
          --health-retries 5

    steps:
      - name: Checkout
        uses: actions/checkout@v4

      - name: Install Rust toolchain
        uses: dtolnay/rust-toolchain@stable
        with:
          components: rustfmt, clippy

      - name: Cache cargo registry
        uses: actions/cache@v4
        with:
          path: |
            ~/.cargo/registry
            ~/.cargo/git
            target
          key: ${{ runner.os }}-cargo-${{ hashFiles('**/Cargo.lock') }}
          restore-keys: ${{ runner.os }}-cargo-

      - name: Set up database schema
        run: |
          sudo apt-get update && sudo apt-get install -y postgresql-client
          psql -h localhost -U sap -d sap \
            -f migrations/001_pgvector.sql \
            -f migrations/002_sap_schema.sql
        env:
          PGPASSWORD: sap_test

      - name: Check formatting
        run: cargo fmt --check

      - name: Clippy
        run: cargo clippy --workspace -- -D warnings

      - name: Run tests
        run: cargo test --workspace
        env:
          SAP_REDIS_URL: redis://localhost:6379
          SAP_POSTGRES_URL: postgres://sap:sap_test@localhost:5432/sap

  js:
    name: JS (lint + typecheck)
    runs-on: ubuntu-latest

    steps:
      - name: Checkout
        uses: actions/checkout@v4

      - name: Setup Bun
        uses: oven-sh/setup-bun@v1
        with:
          bun-version: latest

      - name: Cache bun dependencies
        uses: actions/cache@v4
        with:
          path: ~/.bun/install/cache
          key: ${{ runner.os }}-bun-${{ hashFiles('bun.lockb') }}
          restore-keys: ${{ runner.os }}-bun-

      - name: Install dependencies
        run: bun install --frozen-lockfile

      - name: Lint
        run: bun run lint

      - name: Typecheck
        run: bun run typecheck

      - name: Test (JS)
        run: bun run test
```

**Category**: `quick` | **Skills**: [`programming`]

**Verify**: Push to branch → CI triggers. Check GitHub Actions tab for green checkmarks on both `rust` and `js` jobs. The `rust` job must pass `cargo fmt`, `cargo clippy`, and `cargo test --workspace`.

---

## Execution Order (Ultrawork Agent)

The ultrawork executor should process tasks in this order for maximum parallelism:

**Phase 1a — Foundation (sequential)**:
1. Task 1: Root Cargo workspace + toolchain → commit
2. Task 9: Postgres migrations (independent) → commit
3. Task 10: Docker Compose (independent) → start services for testing

**Phase 1b — Core crates (parallel after T1)**:
4. Task 2: sap-core (blocking for T6, T7)
5. Task 3: sap-queue (blocking for T4)
6. Task 5: sap-audio (independent, can start immediately)

**Phase 1c — Dependent crates (after T2+T3 complete)**:
7. Task 4: sap-redis → depends on T2 + T3
8. Task 6: sap-model → depends on T2

**Phase 1d — Test utilities (after all crate APIs exist)**:
9. Task 7: sap-testutil → depends on T2+T3+T4+T5+T6

**Phase 1e — Build system + CI (independent)**:
10. Task 8: Bun+Turborepo (independent of all Rust tasks)
11. Task 11: CI config (can write at any time, final gate)

**Final gate**:
- `cargo test --workspace` → all green
- `turbo typecheck` → all green (tolerate warnings from missing service crates)
- Push → CI green on both jobs

---

## Acceptance Criteria

- [ ] `Cargo.toml` at repo root is a valid virtual workspace with all 6 crates as members
- [ ] `rust-toolchain.toml` specifies stable channel
- [ ] `.gitignore` covers target/, node_modules/, docker/models/, .env, .turbo/, dist/
- [ ] `cargo test -p sap-core` passes (config tests, serde round-trip for all domain types)
- [ ] `cargo test -p sap-queue` passes (all 10 message types round-trip, stream name constants stable)
- [ ] `cargo test -p sap-redis` passes (consumer, producer, fan-in exactly-once, pub/sub, job state CRUD)
- [ ] `cargo test -p sap-audio` passes (WAV read/write round-trip, VAD detects speech/silence, denoiser trait)
- [ ] `cargo test -p sap-model` passes (all 4 model client traits tested with wiremock)
- [ ] `cargo test -p sap-testutil` passes (synthetic WAV generators, fake Redis)
- [ ] `cargo test --workspace` passes (all crates green)
- [ ] `cargo clippy --workspace -- -D warnings` passes (zero clippy warnings)
- [ ] `cargo fmt --check` passes (zero formatting violations)
- [ ] `turbo typecheck` executes the pipeline (cargo check runs for each service wrapper)
- [ ] `bun install` succeeds, creates `bun.lockb`
- [ ] `docker compose -f docker/docker-compose.yml up -d` starts redis + postgres with migrations applied
- [ ] `psql -h localhost -U sap -d sap -c "\dt"` shows 5 tables (jobs, job_stages, speaker_enrollments, speaker_samples, service_config)
- [ ] `psql -h localhost -U sap -d sap -c "\d+ speaker_samples"` shows `vector(512)` column
- [ ] `.github/workflows/ci.yml` exists with Rust and JS jobs
- [ ] CI passes on push to `phase-01-monorepo` branch
- [ ] All public items in `crates/sap-*` have rustdoc comments
- [ ] Monorepo structure matches the tree diagram at top of this file

---

## Commit Strategy

Branch: `phase-01-monorepo`

Atomic commits (one per task, in dependency order):

```
1. chore: bootstrap cargo workspace with workspace dependencies
   → Cargo.toml, rust-toolchain.toml, .gitignore

2. feat(core): add sap-core domain types, config, and errors
   → crates/sap-core/ (Cargo.toml, src/lib.rs, config.rs, error.rs, types.rs)

3. feat(queue): add sap-queue stream definitions and message schemas
   → crates/sap-queue/ (Cargo.toml, src/lib.rs, streams.rs, messages.rs)

4. feat(redis): add consumer, producer, fan-in, and pub/sub primitives
   → crates/sap-redis/ (Cargo.toml, src/lib.rs, consumer.rs, producer.rs, fanin.rs, pubsub.rs, job_state.rs)

5. feat(audio): add VAD wrapper and audio I/O utilities
   → crates/sap-audio/ (Cargo.toml, src/lib.rs, io.rs, vad.rs, denoise.rs)

6. feat(model): add ASR and diarization client traits
   → crates/sap-model/ (Cargo.toml, src/lib.rs, asr_primary.rs, asr_secondary.rs, asr_tertiary.rs, diarization.rs)

7. chore: add sap-testutil with synthetic WAV and fake Redis
   → crates/sap-testutil/ (Cargo.toml, src/lib.rs, wav.rs, fake_redis.rs)

8. chore: add bun+turborepo workspace with per-service wrappers
   → package.json, turbo.json, oxlint.json, services/*/package.json (10 files)

9. feat(db): add pgvector extension and SAP schema migrations
   → migrations/001_pgvector.sql, migrations/002_sap_schema.sql

10. chore: add docker-compose for redis and postgres infra
    → docker/docker-compose.yml, docker/config/.gitkeep, docker/models/.gitkeep

11. ci: add GitHub Actions workflow for Rust and JS
    → .github/workflows/ci.yml
```

---

## Risk Register

| Risk | Likelihood | Impact | Mitigation |
|------|-----------|--------|------------|
| `earshot` crate API changes before Phase 1 completes | Low | Medium | Pin exact version in workspace Cargo.toml; VAD has energy-based fallback |
| Redis 0.25 async API differences from earlier versions | Medium | Medium | Tests use real Redis; API drift caught at build time |
| `pgvector/pgvector:pg16` image unavailable on ARM (Apple Silicon) | Low | Low | CI uses ubuntu-latest (x86_64); local dev can use `docker pull --platform linux/amd64` |
| Turborepo 2.x breaking changes in pipeline config | Low | Low | Pin `"turbo": "^2.0.0"` to avoid major version bumps |
| `hound` WAV reading panics on malformed files | Medium | Low | Only used on pre-validated audio; later phase adds validation layer |
| Service crate `Cargo.toml` files don't exist yet (Phase 2+) | High | Low | `turbo typecheck` will show warnings; this is expected and documented |
| Wiremock test port conflicts in CI | Low | Medium | Wiremock binds to random port automatically via `MockServer::start()` |


---

## Live System Additions (PRD: live transcripts + client SDK)

The live transcription system shares infrastructure (Redis, shared volume, Postgres) with the async pipeline but is a separate system. These additions expand the monorepo to accommodate live services and the browser client SDK.

### Updated Monorepo Structure (additions)

```
├── crates/
│   ├── sap-live-core/          # Live domain types: SessionId, Turn, LiveEvent, ChunkFrame
│   └── sap-auth/               # Token minting, validation, refresh (HMAC/JWT)
├── services/
│   ├── live-gateway/            # WebSocket server, dual-tee, session state machine, turn routing
│   ├── fallback-ingest/         # HTTP chunk ingestion (fallback path, simpler than live-gateway)
│   ├── live-correction-worker/  # Rolling correction pass (diff fast-text vs asr-primary)
│   ├── asr-live-fallback/       # Broad multilingual streaming ASR (FunASR-MLT-Nano via sherpa-onnx)
│   └── asr-live-fast-en/        # Example fast-tier language (English, streaming Zipformer)
├── packages/
│   └── sap-client-sdk/          # Browser ReliableAudioRecorder SDK (JS/TS, OPFS, dual-path)
```

### Task 12: Shared crate: sap-live-core
- **WHERE**: `crates/sap-live-core/Cargo.toml`, `crates/sap-live-core/src/lib.rs`, `crates/sap-live-core/src/types.rs`, `crates/sap-live-core/src/events.rs`, `crates/sap-live-core/src/chunk.rs`
- **HOW**:
  - `types.rs`: `SessionId(Uuid)`, `SessionState { Open, Closed, AwaitingCloseAndProcess, Expired }`, `Turn { turn_id, start_ts, end_ts, language, text }`, `RollingCorrectionConfig { enabled, mode: WindowLifetime(u32) | TurnCount(u32) }`
  - `events.rs`: WebSocket event types (serde tagged enums): `TurnStart { language }`, `PartialText { text, ts, word_refs }`, `FinalText { text, ts, word_refs }`, `TurnEnd`, `Correction { spans: Vec<CorrectionSpan> }`, `Ack { watermark: u32 }`, `AuthRefresh { access_token }`
  - `chunk.rs`: Chunk frame parser `[sequence_index: u32 BE][payload_length: u32 BE][flags: u8][payload]`. Flags: audio_chunk, end_of_stream. `parse_frame(bytes) -> Result<ChunkFrame>`, `reorder_chunks(chunks) -> Vec<u8>` (sort by sequence_index, handle duplicates idempotently).
  - Tests: serde round-trip for all events, chunk frame parse/reorder/duplicate-idempotency
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-live-core`

### Task 13: Shared crate: sap-auth
- **WHERE**: `crates/sap-auth/Cargo.toml`, `crates/sap-auth/src/lib.rs`, `crates/sap-auth/src/token.rs`, `crates/sap-auth/src/middleware.rs`
- **HOW**:
  - `token.rs`: `AccessToken` / `RefreshToken` types. `mint_tokens(session_id) -> (AccessToken, RefreshToken)` — HMAC-based by default, JWT as configurable alternative. Configurable lifetimes: access default 2h, refresh default 24h. `validate_access_token(token) -> Result<SessionId>`. `validate_refresh_token(token) -> Result<(SessionId, new AccessToken)>`.
  - `middleware.rs`: Axum middleware/extractor for Bearer token validation. WebSocket upgrade handler that accepts token from query param (`?access_token=...`). In-band auth_refresh message handler.
  - Secret management: signing key from env var or mounted secret file. Non-rotating refresh tokens for MVP.
  - Tests: mint→validate round-trip, expired token rejection, invalid signature rejection, refresh flow
- **Category**: `ultrabrain` | **Skills**: [`programming`, `security-review`]
- **Verify**: `cargo test -p sap-auth`

### Task 14: Service stubs for live services
- **WHERE**: `services/live-gateway/Cargo.toml`, `services/fallback-ingest/Cargo.toml`, `services/live-correction-worker/Cargo.toml`, `services/asr-live-fallback/Cargo.toml`, `services/asr-live-fast-en/Cargo.toml` — each with `package.json` for turborepo
- **HOW**: Binary crate stubs with `main.rs` printing service name + `cargo build` succeeds. Dependencies: tokio, axum (for HTTP services), tokio-tungstenite (for live-gateway). Include in Cargo workspace members. Add to `turbo.json` pipeline.
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo build -p live-gateway` compiles; `turbo typecheck` passes

### Task 15: Package: sap-client-sdk
- **WHERE**: `packages/sap-client-sdk/package.json`, `packages/sap-client-sdk/src/index.ts`, `packages/sap-client-sdk/tsconfig.json`
- **HOW**: TypeScript package. Exports `ReliableAudioRecorder` class (stub initially). Dependencies: none (browser-only, no Node deps). Build with bun. Package.json: `"name": "@sap/client-sdk", "main": "./src/index.ts"`. Include in bun workspace + turborepo.
- **Category**: `quick` | **Skills**: [`frontend`, `programming`]
- **Verify**: `bun build packages/sap-client-sdk` succeeds; `turbo typecheck --filter @sap/client-sdk` passes

### Task 16: CI updates
- Extend `.github/workflows/ci.yml`: add `sap-live-core`, `sap-auth`, and all live service crates to Rust CI job. Add `@sap/client-sdk` to JS CI job.
- **Verify**: CI passes on push

### Updated Acceptance Criteria
- [ ] `cargo test -p sap-live-core` passes (events, chunk frame parsing)
- [ ] `cargo test -p sap-auth` passes (token mint/validate/refresh)
- [ ] All live service stubs compile
- [ ] `@sap/client-sdk` builds with bun
- [ ] CI includes live crates and SDK package

### Updated Commit Strategy (additions)
12. `feat(sap-live-core): add live domain types, events, and chunk framing`
13. `feat(sap-auth): add HMAC token minting, validation, and refresh`
14. `chore: add live service stubs (live-gateway, fallback-ingest, correction-worker, asr-live-*)`
15. `feat(sap-client-sdk): scaffold browser ReliableAudioRecorder package`
16. `ci: add live crates and SDK to CI workflow`
