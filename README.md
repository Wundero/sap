# SAP — Speech Transcription Pipeline

Production-oriented audio transcription pipeline. Accepts audio, runs it through a
multi-stage worker pipeline (diarization → transcription → alignment → reconciliation →
speaker labeling → finalization), and returns timestamped, speaker-labeled transcripts
with QA scoring and confidence-based escalation.

## Quick start

```bash
# 1. Fetch model weights (run once, from an internet-connected machine)
bash scripts/fetch-models.sh

# 2. Start the full stack (Redis, Postgres, model services, workers, gateway, admin)
docker compose -f docker/docker-compose.yml up -d

# 3. Submit audio for transcription
curl -X POST http://localhost:3000/v1/transcriptions \
  -F "audio=@tests/e2e/fixtures/sample_audio.wav" \
  -F 'request={"audio_path":"x","webhook_url":null}'

# 4. Poll for the result
curl http://localhost:3000/v1/transcriptions/<job_id>
```

The gateway holds the HTTP connection (up to `max_http_wait_seconds`, default 120) and
returns the result directly when the job completes; otherwise it returns `202` and the
result is retrievable via `GET /v1/transcriptions/{job_id}`.

## Features

- **Transcription** — multi-model pipeline (Qwen3-ASR primary + Whisper secondary +
  Parakeet-TDT tertiary) with per-segment timestamps, language detection, and confidence.
- **Speaker diarization** — pyannote segmentation + 3D-Speaker embeddings.
- **Escalation & reconciliation** — low-confidence segments are re-transcribed by
  secondary (`escalation_width=1`) and tertiary (`escalation_width=2`, ROVER merge) models.
- **QA scoring** — per-segment agreement score; low-agreement segments flagged for review.
- **Speaker labeling** — five tiers: passthrough, count-only, in-cluster (pgvector),
  external API, external Postgres.
- **Webhooks** — deliver the result to a `webhook_url` on completion.
- **Crash resilience** — Redis Streams consumer groups + PEL + `XAUTOCLAIM`; killed workers
  resume exactly the stage they were on, with a dead-letter queue after N failed deliveries.
- **Live transcription** (in progress) — streaming WebSocket ASR (fast-en + fallback tiers).

## Tech stack

| Layer | Technology |
|---|---|
| Pipeline workers | Rust (edition 2024), Tokio, Axum |
| Queuing | Redis 7 Streams (consumer groups, PEL, XAUTOCLAIM) |
| Persistence | Postgres 16 + pgvector |
| Model serving | sherpa-onnx, vLLM (Qwen3-ASR) |
| Admin dashboard | Next.js 15, tRPC, Drizzle, better-auth, Tailwind |
| Orchestration | Turborepo, Docker Compose (dev) / Docker Swarm (prod) |

## Documentation

| Doc | Contents |
|---|---|
| [docs/architecture.md](docs/architecture.md) | Pipeline flow, Redis Streams design, escalation/reconciliation, speaker labeling, gateway delivery |
| [docs/api.md](docs/api.md) | HTTP API reference, request/response schemas, webhook payload |
| [docs/deployment.md](docs/deployment.md) | Compose (dev) and Swarm (prod) deployment, config, scaling, backup |
| [docs/development.md](docs/development.md) | Local setup, build/test/lint, contributing, adding a stage |
| [docs/runbook.md](docs/runbook.md) | Operations: monitoring, troubleshooting, backup/recovery |
| [docs/configuration.md](docs/configuration.md) | Config file + env var reference |
| [docs/airgapped-build.md](docs/airgapped-build.md) | Building model images without internet access |
| [docs/live-architecture.md](docs/live-architecture.md) | Live transcription system design |
| [docs/live-api.md](docs/live-api.md) | Live WebSocket protocol + session API |

## Repository layout

```
crates/      Shared Rust libraries (sap-core, sap-queue, sap-redis, sap-audio, sap-auth, ...)
services/    Binary service crates (gateway, stage workers, model services)
admin/       Next.js admin dashboard
migrations/  Postgres SQL migrations
docker/      Compose + Swarm files, config stubs, model mount
plans/       Phase implementation plans
docs/        Architecture, API, deployment, development, runbook
tests/       e2e + smoke test suites
```

## Development

```bash
cargo build --workspace           # build all Rust crates
cargo test --workspace            # run all Rust tests
cargo clippy --workspace -- -D warnings
cargo fmt --check
bun run lint && bun run typecheck # JS/TS checks
```

See [docs/development.md](docs/development.md) for the full setup and test invocations.
