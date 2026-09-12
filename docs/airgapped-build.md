# Airgapped Build & Deployment Guide

Operational guide for deploying SAP in an environment with **no internet access**. The runtime is fully offline by design: all model weights are baked into Docker images at build time, and all healthchecks call `localhost` only (no external network dependency).

---

## 1. Overview

**Airgapped** means the deployment host has no egress. The split between build-time and run-time responsibilities:

| Phase | Needs internet? | What happens |
|---|---|---|
| Model download | ✅ yes (build machine) | `scripts/fetch-models.sh` pulls ONNX/vLLM weights |
| Base image pull | ✅ yes (build machine) | `rust`, `debian:bookworm-slim`, `nvidia/cuda`, `oven/bun`, `pgvector`, `redis` |
| Crate / npm resolution | ✅ yes (build machine) | `cargo`, `bun install` during `docker build` |
| Runtime (everything) | ❌ no | services only talk to Redis/Postgres/model services over the internal overlay network |

**Result**: build once on an internet-connected machine, export a single image archive, transfer it, and run with zero outbound network.

---

## 2. Prerequisites

### Build machine (internet-connected)

- Docker 24+ with BuildKit.
- 50 GB+ free disk (models + image layers + tar archive).
- `git`, `curl`, `tar`, `md5sum`/`sha256sum`.
- `huggingface-cli` (only for Qwen3-ASR / Qwen3-TTS / Chatterbox, see §3).

### Airgapped host

- Docker 24+.
- Docker Swarm initialized (`docker swarm init`).
- GPU drivers + `nvidia-container-toolkit` (only if running `asr-primary`).
- Host directories (created ahead of time):
  - `/var/lib/sap/postgres`, `/var/lib/sap/redis`, `/var/lib/sap/models`, `/tmp/sap-audio`.
- No egress permitted (enforced by firewall / iptables).

---

## 3. Build Preparation (Internet-Connected Machine)

```bash
# 1. Clone at the release tag
git clone <repo> sap && cd sap
git checkout <release-tag>

# 2. Download model weights (NOT the Qwen3-ASR / TTS models, see below)
bash scripts/fetch-models.sh

# 3. Download Qwen3-ASR-1.7B from Hugging Face (requires internet)
huggingface-cli download Qwen/Qwen3-ASR-1.7B --local-dir docker/models/qwen3-asr-1.7b

# 3b. Download TTS models from Hugging Face (requires internet)
huggingface-cli download Qwen/Qwen3-TTS-1.7B --local-dir docker/models/qwen3-tts-1.7b
huggingface-cli download ResembleAI/chatterbox-multilingual-v3 --local-dir docker/models/chatterbox-multilingual-v3

# 4. Build all images, tagged with the release version
for svc in gateway preprocess-worker diarize-worker transcribe-worker \
           align-merge-worker escalate-reconcile-worker speaker-label-worker \
           finalize-worker dlq-worker; do
  docker build -f "services/$svc/Dockerfile" -t "sap-$svc:latest" .
done
docker build -f services/asr-primary/Dockerfile   -t sap-asr-primary:latest   .
docker build -f services/asr-secondary/Dockerfile -t sap-asr-secondary:latest .
docker build -f services/asr-tertiary/Dockerfile  -t sap-asr-tertiary:latest  .
docker build -f services/diarization/Dockerfile   -t sap-diarization:latest   .
docker build -f services/asr-live-fallback/Dockerfile -t sap-asr-live-fallback:latest .
docker build -f services/asr-live-fast-en/Dockerfile  -t sap-asr-live-fast-en:latest .
docker build -f services/tts-primary/Dockerfile   -t sap-tts-primary:latest   .
docker build -f services/tts-fallback/Dockerfile  -t sap-tts-fallback:latest  .
docker build -f services/tts-gateway/Dockerfile   -t sap-tts-gateway:latest   .
docker build -f admin/Dockerfile                  -t sap-admin:latest        .

# 5. Export all images to a single archive
docker save -o sap-images.tar \
  sap-gateway:latest \
  sap-preprocess-worker:latest \
  sap-diarize-worker:latest \
  sap-transcribe-worker:latest \
  sap-align-merge-worker:latest \
  sap-escalate-reconcile-worker:latest \
  sap-speaker-label-worker:latest \
  sap-finalize-worker:latest \
  sap-dlq-worker:latest \
  sap-asr-primary:latest \
  sap-asr-secondary:latest \
  sap-asr-tertiary:latest \
  sap-diarization:latest \
  sap-asr-live-fallback:latest \
  sap-asr-live-fast-en:latest \
  sap-tts-primary:latest \
  sap-tts-fallback:latest \
  sap-tts-gateway:latest \
  sap-admin:latest

# 6. Verify the archive
docker images | grep 'sap-' | wc -l   # expect 19
sha256sum sap-images.tar > sap-images.tar.sha256
```

**Package** the following together for transfer:

```
sap-images.tar
sap-images.tar.sha256
docker/docker-stack.yml
scripts/  (if secrets/env files are stored there)
```

---

## 4. Transfer to Airgapped Host

Use a physical or one-way channel: USB drive, cross-domain data diode, or one-way SFTP drop.

```bash
# Verify integrity AFTER transfer, on the airgapped host
sha256sum -c sap-images.tar.sha256
```

Directory layout on the airgapped host:

```
/opt/sap/
├── sap-images.tar
├── sap-images.tar.sha256
└── docker-stack.yml
```

---

## 5. Airgapped Deployment

```bash
# 1. Load images (offline)
docker load -i /opt/sap/sap-images.tar

# 2. Prepare host directories
mkdir -p /var/lib/sap/{postgres,redis,models} /tmp/sap-audio

# 3. Initialize Swarm and label nodes
docker swarm init
docker node update --label-add role=manager "$(hostname)"
# On the GPU node (only if asr-primary is used):
docker node update --label-add gpu=true <gpu-node>

# 4. Deploy the stack (offline — no image pull, no network access)
docker stack deploy -c /opt/sap/docker-stack.yml sap

# 5. Wait for services to become healthy
docker service ls --filter name=sap_
for s in $(docker service ls --filter name=sap_ -q); do
  docker service ps "$s" --format "{{.Name}}: {{.CurrentState}}"
done
```

Configuration is supplied **via env vars** in the stack file (`SAP_REDIS_URL`, `SAP_ASR_*_URL`, `*_MODEL_PATH`, …). See `docs/configuration.md`. For production hardening, replace `BETTER_AUTH_SECRET` and `POSTGRES_PASSWORD` with Docker secrets.

---

## 6. Verification

```bash
# 1. Healthcheck audit — every service reports healthy
for port in 3000 9101 9102 9103 9104 9105 9106 9107 8090 8000 8001 8002 8003; do
  printf "%s: " "$port"; curl -s -o /dev/null -w "%{http_code}\n" "http://localhost:$port/health" || echo fail
done

# 2. Functional test — submit a known audio file
curl -X POST http://localhost:3000/jobs \
  -F "audio=@tests/e2e/fixtures/sample_audio.wav" \
  -F "webhook_url=http://localhost:9999/callback"
# Expect 202 with jobId; poll /jobs/{id} until "completed"

# 3. Confirm zero outbound calls during the test
iptables -L OUTPUT -v -n | grep -v "0 packets"   # or monitor host firewall logs
```

---

## 7. Model Licensing Compliance

All models are open-weight and permit commercial use. Verify each model's license file in its directory before distribution.

| Model | Service | Approx. license |
|---|---|---|
| Qwen3-ASR-1.7B | asr-primary | Apache-2.0 |
| Whisper large-v3 | asr-secondary | MIT |
| Parakeet-TDT 0.6B INT8 | asr-tertiary | CC-BY-4.0 |
| pyannote segmentation 3.0 | diarization | MIT |
| 3D-Speaker embedding | diarization / speaker-label | Apache-2.0 |
| Streaming Zipformer (bilingual zh-en) | asr-live-fallback | Apache-2.0 |
| Streaming Zipformer (English) | asr-live-fast-en | Apache-2.0 |
| Silero VAD | preprocess | MIT |
| Whisper spoken-language ID | preprocess | MIT |

**Obligations**: include attribution in product documentation; do not strip license files from model directories. Confirm the exact license text for each release (licenses are bundled with the model archives downloaded by `scripts/fetch-models.sh`).

---

## 8. Troubleshooting

| Symptom | Likely cause | Fix |
|---|---|---|
| `asr-primary` won't schedule | node lacks `gpu=true` label | `docker node update --label-add gpu=true <node>` |
| postgres/redis volume mount fails | host dir missing | `mkdir -p /var/lib/sap/{postgres,redis}` |
| workers crash with "failed to load SapConfig" | `SAP_REDIS_URL` not set | verify env vars in stack; see `docs/configuration.md` |
| worker calls `127.0.0.1:8000` and fails | model URLs not overridden for Docker net | set `SAP_ASR_*_URL` / `SAP_DIARIZATION_URL` to container hostnames |
| healthcheck fails (no curl) | image built without `curl` | rebuild; ensure runtime stage installs `curl` |

**Diagnostics**:

```bash
docker service ps <service>              # task state
docker service logs <service>            # container logs
docker node inspect --format '{{.Spec.Labels}}' <node>   # verify labels
```

**Rollback**:

```bash
docker service rollback sap_<service>    # roll back a bad update
docker stack rm sap                      # full teardown
docker stack deploy -c docker-stack.yml sap   # redeploy
```
