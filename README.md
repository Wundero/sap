# SAP — Speech Processing Platform

Self-hosted speech platform that covers the full lifecycle of audio: asynchronous batch
transcription, low-latency live transcription, streaming text-to-speech, and a
conversational voice agent. Everything runs in your own infrastructure, from raw audio in
to timestamped, speaker-labeled transcripts and spoken responses out.

Batch transcription flows through a multi-stage worker pipeline (preprocess → diarize →
transcribe → align/merge → escalate/reconcile → speaker label → finalize) over Redis
Streams, returning timestamped, speaker-labeled transcripts with QA scoring and
confidence-based escalation. Live transcription streams audio over WebSocket with
multi-stream and multi-channel support. TTS and the voice agent sit on top of the same
runtime for real-time speech in and speech out.

## Unified platform (in progress)

The repository is being rebuilt around the design in
[docs/specs/2026-12-23-unified-platform-design.md](docs/specs/2026-12-23-unified-platform-design.md).
The legacy services below are still present until their replacements have coverage.

The new entry point is `services/sap` (`sap-server` binary). It can run `api` and/or
`worker` roles against Postgres:

```bash
DATABASE_URL=postgres://sap:sap@localhost:5432/sap \
SAP_ROLES=api,worker \
SAP_ASR_URL=http://localhost:8081 \
cargo run -p sap-server
```

Upload an audio file, create a job, and read its result:

```bash
curl -X POST http://localhost:8080/v1/audio -H 'Content-Type: audio/wav' --data-binary @audio.wav
curl -X POST http://localhost:8080/v1/jobs -H 'Content-Type: application/json' \
  -d '{"audio_id":"<id>","policy":{"language":"en"}}'
curl http://localhost:8080/v1/jobs/<job_id>
```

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
returns the result directly when the job completes. Otherwise it returns `202` and the
result is retrievable via `GET /v1/transcriptions/{job_id}`.

## Features

### Async transcription

- **Multi-model pipeline** — Qwen3-ASR primary with Whisper secondary and Parakeet-TDT
  tertiary, per-segment timestamps, language detection, and confidence.
- **Speaker diarization** — pyannote segmentation plus 3D-Speaker embeddings, with
  configurable minimum and maximum speaker counts and multi-channel support.
- **Escalation & reconciliation** — low-confidence segments are re-transcribed by
  secondary (`escalation_width=1`) and tertiary (`escalation_width=2`, ROVER merge) models.
- **QA scoring** — per-segment agreement score; low-agreement segments flagged for review.
- **Speaker labeling** — five tiers: passthrough, count-only, in-cluster (pgvector),
  external API, external Postgres, with in-transcript name replacement.
- **Transcription V2** — grouped keyterms with boost, a prompt field, find/replace rules,
  premade modes, filler-word removal, and speaker label controls. See
  [docs/transcription-v2.md](docs/transcription-v2.md).
- **Webhooks** — deliver the result to a `webhook_url` on completion.
- **Crash resilience** — Redis Streams consumer groups + PEL + `XAUTOCLAIM`; killed
  workers resume exactly the stage they were on, with a dead-letter queue after N failed
  deliveries.

### Live transcription

- **Streaming WebSocket ASR** — low-latency partial and final results while audio is still
  in flight.
- **Multi-stream, multi-channel** — each session carries multiple audio streams, each
  stream multiple channels, with per-`(stream_id, channel_index)` attribution and
  cross-stream time alignment. See [docs/live-architecture.md](docs/live-architecture.md).
- **Fast-tier / fallback routing** — fast models serve the hot path; a fallback tier and
  ingest path catch what the fast tier can't handle.
- **Rolling correction** — earlier results are revised as later context arrives.

### Text-to-speech

- **Streaming synthesis** — chunked audio output rather than waiting for the full
  utterance.
- **Tiered routing** — primary TTS model with automatic fallback and hard-error
  signaling.
- **Cancellation** — in-flight synthesis can be cancelled mid-stream. See
  [docs/tts.md](docs/tts.md).

### Voice agent

- **Conversational mode** — spoken turns are transcribed, answered, and spoken back.
- **Wake phrase** — fuzzy-matched activation.
- **Barge-in** — user speech interrupts the agent mid-turn, with auto-cancel of the
  in-flight TTS.
- **End-of-thought detection** — turn-taking without a fixed silence threshold.
- **Dual delivery** — separate client and admin streams. See
  [docs/voice-agent.md](docs/voice-agent.md).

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
| [docs/architecture.md](docs/architecture.md) | System design, Redis Streams pipeline, escalation/reconciliation, speaker labeling |
| [docs/api.md](docs/api.md) | HTTP API reference, request/response schemas, webhook payload |
| [docs/transcription-v2.md](docs/transcription-v2.md) | Transcription V2: keyterms, prompt, find/replace, modes, speaker controls, filler removal |
| [docs/live-architecture.md](docs/live-architecture.md) | Live transcription system design, multi-stream/multi-channel model |
| [docs/live-api.md](docs/live-api.md) | Live WebSocket protocol and session API |
| [docs/tts.md](docs/tts.md) | TTS streaming: routing, cancellation, voice presets |
| [docs/voice-agent.md](docs/voice-agent.md) | Voice agent: state machine, barge-in, dual client/admin streams |
| [docs/deployment.md](docs/deployment.md) | Compose (dev) and Swarm (prod) deployment, scaling, GPU scheduling |
| [docs/configuration.md](docs/configuration.md) | Config file and environment variable reference |
| [docs/development.md](docs/development.md) | Local setup, build/test/lint, contributing |
| [docs/runbook.md](docs/runbook.md) | Operations: monitoring, troubleshooting, backup/recovery |
| [docs/security.md](docs/security.md) | Authentication, authorization, security posture |
| [docs/airgapped-build.md](docs/airgapped-build.md) | Building model images without internet access |

## Repository layout

```
crates/      Shared Rust libraries (sap-core, sap-queue, sap-redis, sap-audio, sap-model, sap-auth, sap-live-core, sap-testutil)
services/    Binary service crates
             ├─ async stage workers (preprocess, transcribe, diarize, align-merge, escalate-reconcile, speaker-label, finalize, dlq)
             ├─ model services (asr-primary, asr-secondary, asr-tertiary, diarization, tts-primary, tts-fallback)
             ├─ live services (live-gateway, asr-live-fast-en, asr-live-fallback, live-correction-worker, fallback-ingest)
             ├─ voice-agent-gateway
             └─ gateway, tts-gateway
packages/    Shared JS/TS packages (sap-client-sdk)
admin/       Next.js admin dashboard
migrations/  Postgres SQL migrations
docker/      Compose + Swarm files, config stubs, model mount
prds/        Product requirement documents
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
