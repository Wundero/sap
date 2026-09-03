# Development

## Prerequisites

- **Rust** (edition 2024) — see `rust-toolchain.toml`
- **Bun** (for the admin dashboard + shared JS/TS packages)
- **Docker** + Compose (for Redis, Postgres, and the model services)
- `sccache` (optional; the workspace sets `rustc-wrapper`)

## Setup

```bash
git clone <repo> && cd sap
docker compose -f docker/docker-compose.yml up -d redis postgres   # infra only
bun install                                                         # JS/TS deps
bash scripts/fetch-models.sh                                        # model weights (once)
```

## Building

```bash
cargo build --workspace                # all Rust crates
bun run build                          # turbo build (JS/TS)
```

The `asr-primary` service is excluded from the workspace (heavy GPU vLLM wrapper) — build it
directly with `cargo build -p asr-primary` if needed.

## Testing

```bash
# Full Rust test suite. sherpa-onnx model services can't link locally — exclude them:
RUSTC_WRAPPER="" cargo test --workspace \
  --exclude asr-secondary --exclude asr-tertiary --exclude diarization \
  --exclude asr-live-fallback --exclude asr-live-fast-en \
  -- --test-threads=1

# Redis/Postgres-dependent tests MUST run single-threaded (shared streams race):
cargo test -p sap-redis -- --test-threads=1
cargo test --test speakers -- --test-threads=1

# JS/TS
bun run test

# e2e (needs Node.js; not runnable under bun — see admin/tests/e2e)
cd admin && bunx playwright test
```

`--test-threads=1` is required for any test touching real Redis because stage streams
(`q:finalize`, etc.) are shared across test binaries. The sccache wrapper breaks rebuilds
under `cargo test` — prefix with `RUSTC_WRAPPER=""`.

## Linting

```bash
cargo clippy --workspace --exclude asr-secondary --exclude asr-tertiary \
  --exclude diarization --exclude asr-live-fallback --exclude asr-live-fast-en \
  -- -D warnings
cargo fmt --check
bun run lint        # oxlint
bun run typecheck
```

Workspace lints: `unsafe_code = "deny"`, `missing_docs = "warn"`, clippy `all`/`pedantic`/
`nursery`/`cargo` at `warn` level.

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

Follow `preprocess-worker` (fan-out) or `diarize-worker` (simple consume→produce) as a
template.

## Git workflow

- Branch per phase (`phase-XX-<name>`), PR to `main`.
- Conventional Commits; atomic commits (one logical change).
- After a large unit of work: `cargo clean`, append findings to `DISCOVERIES.md`, commit +
  push.

## Model weights

`scripts/fetch-models.sh` downloads and lays out model directories under `docker/models/`.
Weights are baked into images at build time (never fetched at runtime) — see
[docs/airgapped-build.md](airgapped-build.md).
