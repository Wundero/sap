# Development

This guide covers local setup, building, the full test and lint surface, and how to
add a new stage worker. It reflects the crates, services, and test suites as of
Phase 21 (transcription V2, live multi-stream, TTS, voice agent).

## Prerequisites

- **Rust** (edition 2024) - see `rust-toolchain.toml` (stable channel, `rustfmt` +
  `clippy` components).
- **Bun** (for the admin dashboard + shared JS/TS packages). The workspace pins
  `bun@1.3.14` via the `packageManager` field.
- **Docker** + Compose (for Redis, Postgres, and the model services).
- `sccache` (optional; the workspace sets `rustc-wrapper`).
- **sherpa-onnx native libraries** (required to link the model-service test
  binaries; see [Model-service linking](#model-service-linking) below).

## Setup

```bash
git clone <repo> && cd sap
docker compose -f docker/docker-compose.yml up -d redis postgres   # infra only
bun install                                                         # JS/TS deps
bash scripts/fetch-models.sh                                        # model weights (once)
```

The Python services (see [Python services](#python-services)) install their own
dependencies with `pip`; they are not managed by Cargo or Bun.

## Building

```bash
cargo build --workspace                # all Rust crates
bun run build                          # turbo build (JS/TS)
```

The Python services (`services/asr-primary`, `services/tts-primary`,
`services/tts-fallback`) are **excluded from the Cargo workspace** because they
are Python (vLLM/FastAPI). Build them directly with `pip`/`docker` (see
[Python services](#python-services)).

## Module layout

### Shared crates (`crates/`)

| Crate | Purpose |
|---|---|
| `sap-core` | Shared types (`Segment`, `TranscriptionRequest`, `JobId`), ROVER, QA scoring, config |
| `sap-live-core` | Live types (`SessionId`, events, chunk framing, messages) |
| `sap-auth` | Access/refresh token signing and middleware (HMAC-SHA256) |
| `sap-audio` | WAV I/O, resampling, SNR estimation, earshot-based VAD |
| `sap-model` | Model-service HTTP clients (vLLM, sherpa-onnx secondary/tertiary, diarization) |
| `sap-queue` | Stream/message constants, stage message types |
| `sap-redis` | Stream consumer groups, PEL/XAUTOCLAIM, `JobState`, `FanInGate`, `CompletionBridge` |
| `sap-testutil` | In-memory fakes (e.g. `FakeRedisClient`) for unit tests; internal-only |

### Services (`services/`)

Rust stage workers and gateways (each exposes a `lib` target so integration
suites can import its handler):

- `preprocess-worker` - VAD/SNR preprocess, fan-out to diarize + transcribe.
- `diarize-worker`, `transcribe-worker` - fan-in producers.
- `align-merge-worker` - segment-to-turn midpoint merge.
- `escalate-reconcile-worker` - escalation gate, width-1 confidence select,
  width-2 ROVER merge, QA scoring.
- `speaker-label-worker` - five-tier speaker labeling.
- `finalize-worker` - result assembly, webhook, completion pub/sub.
- `dlq-worker` - dead-letter queue handler.
- `gateway` - HTTP transcription API.
- `live-gateway` - live transcription WebSocket service.
- `live-correction-worker` - live transcript correction.
- `tts-gateway` - text-to-speech streaming API.
- `voice-agent-gateway` - conversation/voice-agent service.
- `fallback-ingest` - fallback HTTP chunk ingestion (Bearer auth, per-session
  reordering, shared-volume recording).
- Model services: `asr-secondary`, `asr-tertiary`, `diarization`,
  `asr-live-fallback`, `asr-live-fast-en` (sherpa-onnx, Rust).

Key modules added in Phases 18-21:

- `services/finalize-worker/src/{find_replace.rs,modes.rs,annotate.rs,filler.rs,postprocess.rs}`
  - transcription V2 request transforms (find/replace, modes, annotation, filler
    filtering, postprocessing).
- `services/speaker-label-worker/src/name_replace.rs` - speaker name replacement.
- `services/live-gateway/src/{chunk_handler.rs,timeline.rs,recorder.rs,correction_relay.rs,turn_pipeline.rs,model_router.rs}`
  - multi-stream/multi-channel handling: chunk framing, per-stream timeline,
    manifest recording, cross-stream correction relay, turn pipeline, and
    per-`(stream_id, channel_index)` model routing.
- `services/live-correction-worker` - standalone live correction consumer.
- `services/tts-gateway` - TTS tiered routing (primary/fallback), cancellation.
- `services/voice-agent-gateway` - conversation state machine, barge-in,
  dual client/admin streams.
- `services/fallback-ingest` - ingest service for fallback audio.

## Testing

### Canonical green gate

```bash
cargo test --workspace -- --test-threads=1
```

`--test-threads=1` is **required** for any test touching real Redis or Postgres.
Stage streams (`q:finalize`, `q:align-merge`, `q:diarize`, etc.) are shared across
test binaries, so parallel execution causes cross-test stream contamination. Run
every Rust test single-threaded.

The sccache wrapper breaks incremental rebuilds under `cargo test`. Prefix with
`RUSTC_WRAPPER=""` when sccache is active:

```bash
RUSTC_WRAPPER="" cargo test --workspace -- --test-threads=1
```

### Model-service linking

The sherpa-onnx model-service test binaries (`asr-secondary`, `asr-tertiary`,
`diarization`, `asr-live-fallback`, `asr-live-fast-en`) link dynamically against
`libsherpa-onnx-c-api.so` and `libonnxruntime.so`. `sherpa-onnx-sys` does not
build or download these, so you must point the linker at them:

```bash
export SHERPA_ONNX_LIB_DIR=/home/sam/.local/lib/sherpa-onnx/sherpa-onnx-v1.13.4-linux-x64-shared-lib/lib
export LD_LIBRARY_PATH="$SHERPA_ONNX_LIB_DIR:$LD_LIBRARY_PATH"
RUSTC_WRAPPER="" cargo test --workspace -- --test-threads=1
```

If those libraries are not installed, exclude the five model services:

```bash
RUSTC_WRAPPER="" cargo test --workspace \
  --exclude asr-secondary --exclude asr-tertiary --exclude diarization \
  --exclude asr-live-fallback --exclude asr-live-fast-en \
  -- --test-threads=1
```

### Per-crate

```bash
cargo test -p sap-core -- --test-threads=1
cargo test -p sap-redis -- --test-threads=1
cargo test -p <crate> -- --test-threads=1
```

Redis/Postgres-dependent crates (`sap-redis`, the workers, `gateway`) must run
single-threaded for the same stream-isolation reason.

### e2e suites (`tests/e2e`)

The `tests/e2e` package (`e2e-passthrough`) holds 14 test targets:

`passthrough`, `escalation`, `rover`, `qa_scoring`, `speakers`,
`transcription_v2`, `live_asr`, `multi_stream`, `live_handoff`, `live_correction`,
`live_auth`, `live_full_cycle`, `tts`, `voice_agent`.

```bash
# from the workspace root
cargo test -p e2e-passthrough --test transcription_v2 -- --test-threads=1

# or from within the directory
cd tests/e2e && cargo test --test tts -- --test-threads=1
```

Two groups:

- **In-process** (run by default; need only Redis, Postgres, and/or wiremock as
  applicable): `passthrough`, `escalation`, `rover`, `qa_scoring`, `speakers`
  (Postgres + pgvector), `transcription_v2` (Postgres + pgvector), `tts`,
  `voice_agent`.
- **Docker-dependent live/full-stack** (marked `#[ignore]`; require `--ignored`
  plus running model-service infrastructure): `live_asr`, `multi_stream`,
  `live_handoff`, `live_correction`, `live_auth`, `live_full_cycle`.

```bash
# run the ignored live suites (requires the full stack up)
cargo test -p e2e-passthrough --test live_full_cycle -- --ignored --test-threads=1
```

### Integration suites (`tests/integration`)

The `tests/integration` package (`integration`) holds 5 test targets:

`api_contract`, `full_stack`, `crash_full`, `speakers_full`, `live_full_stack`.

```bash
cargo test -p integration --test api_contract -- --test-threads=1
```

`api_contract` runs in-process. `full_stack`, `crash_full`, `speakers_full`, and
`live_full_stack` are `#[ignore]`d and require the full stack:

```bash
cargo test -p integration --test full_stack -- --ignored --test-threads=1
```

### JS/TS

```bash
bun install
bun run test        # turbo run test
bun run lint        # oxlint
bun run typecheck   # tsc --noEmit (turbo)
bun run build       # turbo run build
```

All `bun run` scripts are Turborepo tasks (see `turbo.json`). The admin e2e suite
is separate and runs under Node, not Bun (see `admin/tests/e2e`).

## Linting

```bash
cargo clippy --workspace -- -D warnings
cargo fmt --all -- --check
bun run lint        # oxlint
bun run typecheck
```

If the sherpa-onnx libraries are unavailable, add the same `--exclude` list as
under [Model-service linking](#model-service-linking).

Workspace lints (from `Cargo.toml` `[workspace.lints]`):

- `unsafe_code = "deny"` (FFI-boundary crates override with a documented
  `#[allow(unsafe_code)]`)
- `missing_docs = "warn"` - all public items need doc comments
- `unused_crate_dependencies = "warn"` - only include deps your crate uses
- clippy `all`, `pedantic`, `nursery`, `cargo` at `warn` level

## Python services

Three services are Python and live **outside** the Cargo workspace:

| Service | Role | Stack |
|---|---|---|
| `services/asr-primary` | Qwen3-ASR primary (GPU) | vLLM + FastAPI |
| `services/tts-primary` | TTS primary | vLLM + FastAPI |
| `services/tts-fallback` | TTS fallback | chatterbox-tts + FastAPI |

They are excluded via the `exclude` array in the root `Cargo.toml` and cannot be
built or tested by Cargo. Their dependencies are declared separately in each
service's `requirements.txt` and installed with `pip`. Tests are `pytest` smoke
tests (`tests/test_smoke.py`) run inside each service directory:

```bash
cd services/tts-primary
pip install -r requirements.txt
pytest
```

The `asr-primary` service needs a GPU and model weights; its pytest smoke tests
use FastAPI `TestClient` + mocks and pass without a GPU.

## Adding a new stage worker

1. Create `services/<name>-worker/` with `src/main.rs` + `src/lib.rs` (the `lib` target
   makes the handler testable from integration suites).
2. Define its message type in `crates/sap-queue/src/messages.rs` and its stream constant in
   `crates/sap-queue/src/streams.rs`; add it to `ALL_STAGE_QUEUES` if it's a mainline stage.
3. Implement `handler::process(...)` that: reads job state from the `job:{id}` hash, does the
   work, `HSETNX {stage}_done`, and enqueues the next stage.
4. Register the consumer in `main.rs` (`StreamConsumer::new(conn, stream, group, consumer)`)
   + the `/health` axum liveness server on `HEALTH_PORT`.
5. Add a Dockerfile (cargo-chef multi-stage) and a compose + stack service entry.

Follow `preprocess-worker` (fan-out) or `diarize-worker` (simple consume to produce) as a
template.

## Git workflow

- Branch per phase (`phase-XX-<name>`), PR to `main`.
- Conventional Commits; atomic commits (one logical change).
- After a large unit of work: `cargo clean`, append findings to `DISCOVERIES.md`, commit +
  push.

## Model weights

`scripts/fetch-models.sh` downloads and lays out model directories under `docker/models/`.
Weights are baked into images at build time (never fetched at runtime) - see
[docs/airgapped-build.md](airgapped-build.md).
