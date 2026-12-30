# SAP — Speech Processing Platform

Self-hosted speech platform built around Postgres-backed durable work and configured audio
storage. One service binary runs the API and worker roles; live and asynchronous
transcription share the same processing library and canonical transcript model.

## Architecture

- **API role** — uploads, async jobs and results, live WebSocket sessions and provisional
  transcripts, speaker snippets, streaming TTS, and conversations.
- **Worker role** — claims Postgres work items with leases and fencing, assembles closed
  sessions, transcribes with optional diarization and speaker matching, and prunes expired
  history.
- **Postgres** — authoritative state for jobs, work, audio metadata, sessions, drafts,
  transcripts, speakers, TTS cancellation, and conversations. There is no Redis.
- **Audio destinations** — named local filesystem or S3-compatible stores configured by a
  sysadmin. Audio bytes are never stored in Postgres.
- **Model execution** — GPU speech models run in a crash-isolated child of the shared Rust
  GPU worker (same `sap` binary, no Python ASR service); CPU ASR, diarization, and TTS
  remain separately deployed model services.

See [docs/specs/2026-12-23-unified-platform-design.md](docs/specs/2026-12-23-unified-platform-design.md).

## Quick start

Build and start Postgres, SeaweedFS, and the `sap-server` API container:

```bash
docker compose -f docker/platform-compose.yml up -d --build
curl http://localhost:8080/health
```

This core stack has no worker or model services, so the requests below only upload audio
and queue a job; it stays queued until a worker and model profiles are started as shown
in [platform-deployment.md](docs/platform-deployment.md).

Follow [platform-deployment.md](docs/platform-deployment.md#first-time-credential-setup)
to bootstrap the first sysadmin and app credentials, then run requests with the app key:

```bash
curl -X POST http://localhost:8080/v1/audio \
  -H "Authorization: Bearer $APP_KEY" -H 'Content-Type: audio/wav' \
  --data-binary @sample.wav
curl -X POST http://localhost:8080/v1/jobs \
  -H "Authorization: Bearer $APP_KEY" -H 'Content-Type: application/json' \
  -d '{"audio_id":"<id>","policy":{"language":"en"}}'
curl -H "Authorization: Bearer $APP_KEY" http://localhost:8080/v1/jobs/<job_id>
```

The same page covers the full Compose stack with optional GPU profiles, worker setup, and
a local run on the RTX 4090 machine. Server-mode live sessions and conversations decode
audio with `ffmpeg`; the container image includes it, and host runs need it on `PATH`.

## Features

- Postgres work queue with leases, retries, fencing, and crash recovery.
- Asynchronous transcription with timestamps, optional diarization, and speaker matching
  against snippet embeddings.
- Live sessions with ordered chunk storage, provisional transcripts, client-draft opt-in,
  assembly, and final transcript replacement.
- Named local and S3-compatible audio destinations.
- Speaker snippets with caller-owned identities and embedding storage.
- Streaming TTS with primary/fallback routing and Postgres-backed cancellation.
- Durable conversations with LLM replies, wake phrases, silence-based turn detection,
  barge-in cancellation, and streamed spoken replies.
- Optional finished-job retention pruning.

## Documentation

| Doc | Contents |
|---|---|
| [Unified design](docs/specs/2026-12-23-unified-platform-design.md) | Target design and decisions |
| [Repository audit](docs/specs/2026-12-23-repo-audit.md) | Old architecture audit |
| [Configuration](docs/platform-configuration.md) | TOML and environment reference |
| [Deployment](docs/platform-deployment.md) | Container image, Compose profiles, RTX 4090 run, credentials |
| [Kubernetes/EKS](docs/platform-kubernetes.md) | Helm chart, Karpenter CPU/GPU nodes, workload identity, migrations, network policy |
| [ECS placement](docs/platform-ecs.md) | ARM64 CPU and x86_64 GPU task definition examples |
| [Testing](docs/platform-testing.md) | Postgres and SeaweedFS test containers |
| [Long-session E2E](docs/long-session-e2e.md) | Local hour/2-3h recording path and fake-model test |
| [Sessions](docs/sessions.md) | Streaming input, drafts, provisional/final transcripts |
| [Transcripts](docs/transcripts.md) | Canonical transcript persistence |
| [Speaker snippets](docs/speaker-snippets.md) | Enrollment API and matching |
| [TTS](docs/tts-unified.md) | Streaming synthesis and cancellation |
| [Conversations](docs/conversations.md) | Agent turns and voice WebSocket |
| [ASR pipeline](docs/asr-pipeline.md) | Qwen3/Parakeet/Whisper models, weights, ROVER |
| [Model protocols](docs/model-protocols.md) | Windowed requests and storage-source fetching |
| [Model scout](docs/model-scout.md) | Weekly discovery, candidate manifests, digest, review-only workflow |
| [Auth and quotas](docs/auth-and-quotas.md) | Credential, tenancy, quota, rates, breakers |
| [Queues and retention](docs/queues-and-retention.md) | Partitions, priorities, NOTIFY, retention |
| [SDK gaps](docs/sdk-gaps.md) | Future client capabilities |
| [Releasing](docs/releasing.md) | Package versions, change files, release PRs |

## Repository layout

```
crates/      sap-domain, sap-store, sap-worker, sap-audio-store, sap-processing, sap-audio, sap-gpu-worker
services/    sap (API+worker binary), onnx-whisper, onnx-parakeet, onnx-diarization,
             plus separately built model services (vllm-qwen3-tts, torch-chatterbox) and the Rust GPU worker
packages/    sap-client-sdk (reliable browser capture)
docker/      platform-compose.yml with the server, Postgres, SeaweedFS, and model services
charts/sap/  Helm chart for Kubernetes/EKS (API, worker, GPU worker, model services)
docs/        unified platform documentation
```

## Development

```bash
cargo test -p sap-processing -p sap-store -p sap-worker
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap cargo test -p sap-server
cargo fmt -p sap-domain -p sap-store -p sap-worker -p sap-processing -p sap-audio-store -p sap-gpu-worker -p sap-server
cargo clippy -p sap-domain -p sap-store -p sap-worker -p sap-processing -p sap-audio-store -p sap-gpu-worker -p sap-server --all-targets -- -D warnings
```

Python model services use `uv` for dependency management and a per-service virtual environment:

```bash
(cd services/vllm-qwen3-tts && uv sync && uv run pytest)
(cd services/torch-chatterbox && uv sync && uv run pytest)
```

Run a service locally with `uv run uvicorn serve:app --host 0.0.0.0 --port 8000`.
The GPU/model runtime dependencies are in the `model` extra: `uv sync --extra model`.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and contribution guidelines.
Please report security issues privately according to [SECURITY.md](SECURITY.md), and follow
the [Code of Conduct](CODE_OF_CONDUCT.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in this project by you, as defined in the Apache-2.0 license, shall be
dual-licensed as above, without any additional terms or conditions.
