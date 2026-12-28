# AGENTS.md — SAP Monorepo

## After Every Large Unit of Work

1. Run formatting, tests, and clippy for touched packages.
2. Record non-obvious findings in a new Markdown file under `docs/discoveries/`
   (see `docs/discoveries/README.md`); do not append to an existing file.
3. Commit atomically with Conventional Commits and push.

Do not run workspace-wide `cargo fmt --check` blindly: legacy model-service and admin code
may have formatting debt. Format touched packages.

## Architecture

The unified platform design is `docs/specs/2026-12-23-unified-platform-design.md`.

- `crates/sap-domain` — canonical domain types.
- `crates/sap-store` — Postgres schema, repositories, work claiming, and embedded migrations.
- `crates/sap-worker` — worker runtime with lease renewal.
- `crates/sap-audio-store` — local and S3-compatible audio destinations.
- `crates/sap-processing` — shared ASR, diarization, embedding, speaker matching, and media decoding.
- `services/sap` — API and worker roles in one binary.
- `services/onnx-whisper`, `services/onnx-diarization`, `services/onnx-parakeet` — model services.
- `services/vllm-qwen3-asr`, `services/vllm-qwen3-tts`, `services/torch-chatterbox` — separately built Python model services.

Postgres is the only authoritative datastore. There is no Redis. Audio bytes live in
configured destinations, never in Postgres.

## Tests and infrastructure

```bash
docker compose -f docker/platform-compose.yml up -d postgres s3
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap cargo test -p sap-store -p sap-worker
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap cargo test -p sap-server
cargo test -p sap-processing -p sap-audio-store
TEST_S3_ENDPOINT=http://localhost:8333 REQUIRE_S3_TESTS=1 \
  cargo test -p sap-audio-store --features s3 --test s3_integration
```

`services/onnx-whisper` and `services/onnx-diarization` require native `sherpa-onnx` and
`onnxruntime` libraries to link their tests. `cargo check` works without them.

Python model services use `uv` with per-service `.venv` environments:

```bash
(cd services/vllm-qwen3-asr && uv sync && uv run pytest)
(cd services/vllm-qwen3-tts && uv sync && uv run pytest)
(cd services/torch-chatterbox && uv sync && uv run pytest)
```

Model runtime dependencies (vLLM, Torch, Chatterbox) live in the `model` extra and are
installed in containers with `uv sync --extra model`.

## Workspace lints

- `unsafe_code = "deny"`
- `missing_docs = "warn"`
- `unused_crate_dependencies = "warn"`
- clippy `all`, `pedantic`, `nursery`, `cargo` warnings

Run clippy with `-D warnings` for packages you change.
