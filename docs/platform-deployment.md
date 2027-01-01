# Platform container deployment

The platform ships one `sap-server` image for both runtime roles, an x86-only GPU
variant with the `transcribe-cpp` CUDA backend, and a Compose stack that includes the
server, GPU worker, Postgres, SeaweedFS, and every model service.
To measure speed and cost on a GPU before choosing a machine, see
[gpu-benchmark.md](gpu-benchmark.md).

For Kubernetes and EKS (including Karpenter GPU scheduling, workload identity,
migration hooks, and model NetworkPolicies), see
[platform-kubernetes.md](platform-kubernetes.md) and the chart in `charts/sap`.

## sap-server image

Build the image from the repository root:

```bash
docker build -f services/sap/Dockerfile -t sap-server .
docker build -f services/sap/Dockerfile.gpu -t sap-server-gpu .
```

The image is built with `cargo-chef` and runs on Debian `trixie-slim` as the non-root
`sap` user (UID/GID `10001`). It includes `ffmpeg` for live/recorded audio decoding,
`curl` for health checks, and a writable `/var/lib/sap/audio` directory. The default
image health check probes `GET /health` only when `SAP_ROLES` includes `api`; worker-only
containers report healthy without opening an HTTP port.

The same binary and image select roles with `SAP_ROLES`:

- `SAP_ROLES=api` — public HTTP/WebSocket API and live processing (legacy compatible),
  listening on `SAP_BIND` (default `0.0.0.0:8080`). Set `SAP_ADMIN_BIND` to a separate
  private address to move admin routes off the main listener. Use `SAP_ROLES=api-only`
  (with or without a separate `live` role) to keep live transcription out of API pods.
- `SAP_ROLES=live` — live WebSocket transcription role (also serves the HTTP/WebSocket
  router so it can have its own Service); bounded by `SAP_LIVE_MAX_SESSIONS`.
- `SAP_ROLES=correction` — rolling-correction role with its own concurrency, pending, and
  age limits.
- `SAP_ROLES=recordings` — claims and executes recordings/final-pass work (`recordings`
  priority 0, `live-final` priority 2) using `SAP_RECORDINGS_CONCURRENCY` and
  `SAP_RECORDINGS_QUEUES`. Worker roles require an active worker credential in
  `SAP_WORKER_KEY` and either a model pipeline or at least one ASR URL (`SAP_ASR_URL`,
  `SAP_ASR_PRIMARY_URL`, or `SAP_ASR_TERTIARY_URL`). GPU speech models
  (`backend = "transcribe_cpp"`) run inside a child process (`sap gpu-child`) started by
  the same worker binary; GPU images are x86-only, and `SAP_HEALTH_BIND` exposes
  `/health`, `/ready`, and `/metrics` for worker roles.
- `SAP_ROLES` unset — all four roles in one process for local use;
  `SAP_ROLES=api,live,correction,recordings` is equivalent. Legacy `worker` expands to
  `correction,recordings`.

## Image architectures

| Image | Architectures | Workload |
|---|---|---|
| `sap-server` | `linux/amd64`, `linux/arm64` | API, live, worker, migrations |
| `onnx-whisper` | `linux/amd64`, `linux/arm64` | CPU Whisper ASR |
| `onnx-parakeet` | `linux/amd64`, `linux/arm64` | CPU Parakeet ASR and live `/stream` |
| `onnx-diarization` | `linux/amd64`, `linux/arm64` | CPU diarization and embeddings |
| `sap-server-gpu` | `linux/amd64` | Shared NVIDIA GPU speech worker |
| `vllm-qwen3-tts` | `linux/amd64` | NVIDIA GPU TTS |
| `torch-chatterbox` | `linux/amd64` | NVIDIA GPU TTS fallback |

CPU images build and run on both x86_64 and ARM64. The three ONNX CPU Dockerfiles select
the sherpa-onnx v2.0.4 archive for `TARGETARCH` (`amd64`/`arm64`) and verify its pinned
SHA-256 checksum before extracting it. GPU images stay x86_64-only because AWS's ARM GPU
instance family (G5g) has an older GPU with 16 GB of memory; schedule GPU work on x86
machines.

The `Images` workflow (`.github/workflows/images.yml`) publishes CPU images for both
architectures under one tag by building natively on x86 and ARM runners and combining
the per-architecture images with `docker buildx imagetools create`. Run it manually with
a tag or push a `v*` tag; images are pushed to `ghcr.io/<owner>/<image>:<tag>` (the
intermediate `-amd64`/`-arm64` tags are also pushed). GPU images are built and pushed for
`linux/amd64` only. To build a multi-arch CPU image locally and push it:

```bash
docker buildx build --platform linux/amd64,linux/arm64 \
  -f services/onnx-whisper/Dockerfile -t "$REGISTRY/onnx-whisper:$TAG" --push .
```

ARM images build for the baseline `aarch64-unknown-linux-gnu` target; they do not enable
Graviton-generation-specific target features. `sap-server` and the ONNX CPU services
detect CPU features at runtime and log one `CPU detected` line at startup containing the
architecture, CPU model (including Neoverse/Graviton part names), logical CPU count, and
detected features. Check that line when Fargate places tasks on different Graviton
generations.

For ECS task definitions, see [platform-ecs.md](platform-ecs.md).

All other configuration uses the same environment variables and `SAP_CONFIG` TOML file
documented in [platform-configuration.md](platform-configuration.md). For a bootstrap
run outside the default entrypoint, pass the subcommand after the image or service name
and supply `DATABASE_URL` plus `SAP_BOOTSTRAP_CONFIRM=1`; for example, from a standalone
container using the host-mapped Compose Postgres:
`docker run --rm --network host -e SAP_BOOTSTRAP_CONFIRM=1 -e DATABASE_URL=postgres://sap:sap@localhost:5432/sap sap-server bootstrap-sysadmin`.
The Compose bootstrap flow below sets both variables automatically.

## Compose stack

`docker/platform-compose.yml` defines the following services:

| Service | Profiles | Host port | Notes |
|---|---|---|---|
| `postgres` | default | `5432` | Postgres 16 with pgvector |
| `s3` | default | `8333` | SeaweedFS S3-compatible store |
| `sap-server` | default | `8080` | API+live roles by default; override `SAP_ROLES` to add worker roles |
| `onnx-whisper` | `asr` | `127.0.0.1:8081` | CPU Whisper ONNX model |
| `onnx-parakeet` | `asr` | `127.0.0.1:8084` | CPU Parakeet ONNX model |
| `onnx-diarization` | `diarization` | `127.0.0.1:8082` | CPU diarization and embeddings |
| `gpu-worker` | `gpu-worker` | `127.0.0.1:8088` | Shared Rust NVIDIA GPU ASR worker (opt-in, requires config) |
| `vllm-qwen3-tts` | `tts`, `gpu` | `127.0.0.1:8086` | NVIDIA GPU TTS model |
| `torch-chatterbox` | `tts`, `gpu` | `127.0.0.1:8087` | NVIDIA GPU fallback TTS model |
| `mailpit` | `email` | `127.0.0.1:1025`, `127.0.0.1:8025` | Local SMTP mail catcher with STARTTLS; never sends real mail |

GPU services are never started by a plain `docker compose up`; select them with the
`tts` profile or the `gpu` profile. Model weights are mounted read-only from
`docker/models` into the containers. The GPU worker reads `[pipeline]` and
`[gpu_worker]` from `SAP_GPU_CONFIG` (default `docker/gpu-worker.example.toml`, a minimal
fallback; copy/edit it or point at your config and add `transcribe_cpp` GGUF
manifests/weights before selecting `--profile gpu-worker`). Fetch ONNX
weights before using model profiles:

```bash
scripts/fetch-models.sh
```

The script also prints the Hugging Face `huggingface-cli download` commands for the
Qwen3-TTS and Chatterbox weights, which are not downloadable from the sherpa-onnx
releases. Compose publishes model ports on `127.0.0.1` only; keep them on a trusted
network and, when setting `SAP_INTERNAL_TOKEN`, use the same value for `sap-server` and
every model service.

Model endpoint environment variables are loaded from `docker/env/` files that match the
enabled profiles. Empty or unset model URLs disable that integration, so a partial profile
never points `sap-server` at containers that were not started:

| File | Model endpoints |
|---|---|
| `docker/env/full.env` | CPU ASR, diarization/embedding, and TTS services |
| `docker/env/asr.env` | CPU ASR services |
| `docker/env/diarization.env` | Diarization and embedding service |
| `docker/env/tts.env` | GPU TTS and fallback services |
| `docker/env/gpu.env` | GPU TTS services (GPU ASR uses `gpu-worker` config) |

When combining profiles, pass every matching file (for example, add
`--env-file docker/env/diarization.env` to enable diarization and speaker matching on a
GPU-only stack).

Start the core stack (Postgres, SeaweedFS, and the API):

```bash
docker compose -f docker/platform-compose.yml up -d --build
```

Start the full stack including all model services:

```bash
docker compose -f docker/platform-compose.yml \
  --env-file docker/env/full.env \
  --profile asr --profile diarization --profile tts up -d --build
```

Start the GPU TTS services alongside the API with `--profile gpu`. The GPU worker is an
opt-in `gpu-worker` profile because it needs a pipeline config and worker key:

```bash
SAP_WORKER_KEY="$WORKER_KEY" SAP_GPU_CONFIG=./docker/gpu-worker.toml \
  docker compose -f docker/platform-compose.yml \
  --env-file docker/env/gpu.env --profile gpu --profile gpu-worker up -d --build
```

Jobs using the GPU pipeline may still be submitted to the `gpu` queue
(`POST /v1/jobs` with `"queue": "gpu"`). Helm's `gpuWorker.queues` defaults to
`gpu,recordings,live-final`; legacy queue overrides (Compose `SAP_WORKER_QUEUES` or
`worker.queues`/`gpuWorker.queues`) are expanded with `recordings` and `live-final` so new
recordings and final-pass jobs are still claimed. The worker role defaults to
`recordings,live-final,default`.

The default `SAP_ROLES=api,live` keeps the core stack startable before a worker credential
exists while live transcription stays enabled. After creating a worker key as shown below, enable the worker role with the same
model profile and env-file arguments as the stack you started; for the full stack:

```bash
SAP_ROLES=api,worker SAP_WORKER_KEY="$WORKER_KEY" \
  docker compose -f docker/platform-compose.yml --env-file docker/env/full.env \
  --profile asr --profile diarization --profile tts up -d sap-server
```

## Local run on the RTX 4090 machine

The local GPU host has an NVIDIA RTX 4090 (24 GB VRAM). Install the NVIDIA driver and
NVIDIA Container Toolkit so Docker exposes the `nvidia` runtime, then verify it sees the
GPU:

```bash
docker info --format '{{json .Runtimes}}'
nvidia-smi
```

Download the ONNX/TTS model weights into `docker/models` on the internet-connected build
host, stage the GPU worker GGUF manifests/weights, then start the full stack from the
repository root. The GPU worker and GPU TTS services request one NVIDIA device each via
Compose device reservations:

```bash
scripts/fetch-models.sh
# Follow the printed huggingface-cli commands for qwen3-tts-1.7b and chatterbox-multilingual-v3.
docker compose -f docker/platform-compose.yml \
  --env-file docker/env/full.env \
  --profile asr --profile diarization --profile tts up -d --build
```

Check container state and the published health endpoints:

```bash
docker compose -f docker/platform-compose.yml ps
curl -fsS http://localhost:8080/health
curl -fsS http://localhost:8081/health   # onnx-whisper
curl -fsS http://localhost:8084/health   # onnx-parakeet
curl -fsS http://localhost:8082/health   # onnx-diarization
curl -fsS http://localhost:8088/ready    # gpu-worker
curl -fsS http://localhost:8088/metrics  # gpu-worker metrics
curl -fsS http://localhost:8086/health   # vllm-qwen3-tts
curl -fsS http://localhost:8087/health   # torch-chatterbox
```

The GPU worker loads all configured GGUF models during startup and fails fast if they do
not fit detected GPU memory; TTS models load lazily on the first request. If VRAM is
tight, start only the profiles you need; for CPU transcription without TTS (including
diarization and speaker matching):

```bash
docker compose -f docker/platform-compose.yml \
  --env-file docker/env/asr.env --env-file docker/env/diarization.env \
  --profile asr --profile diarization up -d --build
```

Use `docker compose -f docker/platform-compose.yml logs -f sap-server` to inspect server
logs. The `docker/env/*.env` files point at the in-network service names
(`onnx-whisper:8080`, `onnx-parakeet:8080`, `onnx-diarization:8080`,
`vllm-qwen3-tts:8000`, `torch-chatterbox:8000`), while the
host-side test and eval tools use the published `127.0.0.1` ports above.

## Local email with Mailpit

Email delivery is off by default in Compose. To exercise it without sending real
mail, start the opt-in `email` profile with the local example file:

```bash
docker compose -f docker/platform-compose.yml \
  --env-file docker/env/email.env \
  --profile email up -d --build postgres mailpit sap-server
```

This routes SMTP over STARTTLS to `mailpit` (`docker/email/` holds the local-only
certificate and CA); view captured messages at `http://127.0.0.1:8025`.
`docker/env/email.env` includes a local-only encryption key. The outbox worker runs
when `SAP_ROLES=api,worker` with a valid `SAP_WORKER_KEY`; `sap email test --to
dev@example.com` queues and sends one message synchronously. See
[email.md](email.md) for configuration, the minimal SES policy, SNS bounce/
complaint verification, and retention details.

## First-time credential setup

`SAP_AUTH_MODE` defaults to `api_key`, so `/v1/*` routes require a tenant/app key while
`/health` stays open. Bootstrap the first sysadmin credential once against the Compose
Postgres service. Run the bootstrap command while only Postgres (and optionally the API)
is running; `docker compose run` starts `postgres` because of `depends_on`:

```bash
docker compose -f docker/platform-compose.yml run --rm \
  -e SAP_BOOTSTRAP_CONFIRM=1 sap-server bootstrap-sysadmin
```

Copy the printed `sapk_...` key immediately; it is shown once and only its hash is
stored. Put it in your shell, then start the API if it is not already running:

```bash
export SAP_ADMIN_KEY='sapk_...'
docker compose -f docker/platform-compose.yml up -d --build sap-server
```

Create a tenant, an app, allow the local audio destination, and mint an app key and a
worker key (`jq` is used to extract IDs and secrets):

```bash
TENANT_ID=$(curl -fsS -X POST http://localhost:8080/v1/admin/tenants \
  -H "Authorization: Bearer $SAP_ADMIN_KEY" -H 'Content-Type: application/json' \
  -d '{"name":"local"}' | jq -r .id)

APP_ID=$(curl -fsS -X POST http://localhost:8080/v1/admin/apps \
  -H "Authorization: Bearer $SAP_ADMIN_KEY" -H 'Content-Type: application/json' \
  -d "{\"tenant_id\":\"$TENANT_ID\",\"name\":\"local-app\"}" | jq -r .id)

curl -fsS -X POST "http://localhost:8080/v1/admin/apps/$APP_ID/destinations" \
  -H "Authorization: Bearer $SAP_ADMIN_KEY" -H 'Content-Type: application/json' \
  -d '{"name":"local"}'

APP_KEY=$(curl -fsS -X POST "http://localhost:8080/v1/admin/apps/$APP_ID/keys" \
  -H "Authorization: Bearer $SAP_ADMIN_KEY" -H 'Content-Type: application/json' \
  -d '{"role":"member","scopes":["audio:write","jobs:read","live:use","snippets:write","tts:use","conversation:use","grants:manage"]}' \
  | jq -r .key)

WORKER_KEY=$(curl -fsS -X POST http://localhost:8080/v1/admin/worker-keys \
  -H "Authorization: Bearer $SAP_ADMIN_KEY" -H 'Content-Type: application/json' -d '{}' \
  | jq -r .key)
```

The app key authenticates `/v1/*` requests as `Authorization: Bearer $APP_KEY`. The
worker key is required for a worker role and can be passed on the Compose command line as
shown above (`SAP_WORKER_KEY="$WORKER_KEY"`). Both keys are stored hashed in Postgres;
save them in your password manager or secret store rather than in the repository. To
protect model-service calls, also generate a shared internal token and pass it to every
service that needs it, for example through a local `.env` file:

```bash
openssl rand -hex 32   # set as SAP_INTERNAL_TOKEN for sap-server and all model containers
```
