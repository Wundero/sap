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
- `crates/sap-gpu-worker` — crash-isolated shared GPU speech worker (child supervisor and `transcribe-cpp` adapter).
- `services/sap` — API and worker roles in one binary.
- `services/onnx-whisper`, `services/onnx-diarization`, `services/onnx-parakeet` — model services.
- `services/vllm-qwen3-tts`, `services/torch-chatterbox` — separately built Python TTS model services (GPU speech recognition runs in the Rust GPU worker).

Postgres is the only authoritative datastore. There is no Redis. Audio bytes live in
configured destinations, never in Postgres.

## Corpus allowed uses

Every tool that uses corpus data for evaluation, tuning, training, or speaker identification
must call the shared allowed-use check (`Corpus::item_allows` / `RunRecord::item_allows` and
the filtering helpers built on them). Never add a CLI flag that overrides an allowed-use
check; changing permission means editing the corpus manifest.

- `run`, `e2e`, `report`, and `compare` include only items allowed for `evaluation`.
- `rescore` and `report --models` include only items allowed for `tuning`.
- Filtering leaves disallowed items out by default and reports how many and from which
  sources; `--strict` fails instead, and an empty result is always an error.
- Saved runs record each item's effective allowed uses. Items or older run files with no
  recorded uses are refused for tuning and training.
- Data must both allow tuning and belong to the `dev` split before it may choose weights,
  thresholds, ROVER settings, gates, or other settings.
- Future ROVER/threshold tuning, evaluation gates and shadow mode, fine-tuning exports
  (including validation data), and enrolled-speaker tests must use the same check.

## Test credentials and fixtures

Never commit literal credentials that match a provider's recognizable format in tests,
fixtures, docs or examples. GitHub secret scanning will flag them even when they are
fake. Use an obvious non-format placeholder where the code allows it. If a parser or
signer requires a provider-shaped value, build it at runtime in a clearly named test
helper from non-credential parts so the source file contains no complete pattern.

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
