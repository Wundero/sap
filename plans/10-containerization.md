# Phase 10: Containerization, Docker Compose, Swarm Stack, Airgapped Build

**Goal**: Every service containerized with proper multi-stage Dockerfiles. `docker-compose.yml` (local dev) and `docker-stack.yml` (Swarm deploy) structurally in sync. Airgapped build process documented end to end. Healthchecks on every service, no external network dependency.

> **Reconciliation note (2026-09-03)**: This plan was originally written 2025-07-20, before the repo reached Phase 09. The repo has since diverged in several ways. This version is reconciled to the current codebase. See "Reconciliation Summary" below for the divergences that override the original spec.

---

## Reconciliation Summary (REQUIRED READING)

The original plan assumed a state that does not match the repository. Implement **against this section**, not the stale details elsewhere.

| # | Topic | Original plan assumed | Actual repo state (reconciled) |
|---|---|---|---|
| 1 | Binary/package names | `sap-gateway`, `sap-preprocess-worker`, … | `gateway`, `preprocess-worker`, `diarize-worker`, `transcribe-worker`, `align-merge-worker`, `escalate-reconcile-worker`, `speaker-label-worker`, `finalize-worker`, `dlq-worker`, `asr-*`, `diarization`, `admin`. **No `sap-` prefix on Rust package/binary names.** |
| 2 | Gateway port | `8080` | `3000` (HTTP API). Admin dashboard proxies on host `3001` → container `3000`. |
| 3 | Worker health ports | `9101`–`9107` | Workers are pure Redis stream consumers with **no HTTP server**. Health ports `9101`–`9107` must be **added** (see Task 6). `dlq-worker` already serves `/health` on `8090`. |
| 4 | Model service ports | internal `8000`–`8003` | Model services bind `8080` **internally** (sherpa-onnx Rust services); host maps `8001`–`8005` → container `8080`. `asr-primary` (Python vLLM) binds `8000` directly. |
| 5 | Config mechanism | `/etc/sap/config.toml` mounted per service | `sap.toml` (figment) + `SAP_`-prefixed env vars via `sap_core::config::SapConfig`, plus service-specific `PORT` / `*_MODEL_PATH` env vars. **No `/etc/sap/config.toml`.** |
| 6 | Config-file consistency | uniform `sap.toml` | **Inconsistent today**: `preprocess`, `transcribe`, `diarize`, `escalate-reconcile` use `SapConfig` (reads `sap.toml` + `SAP_*`); `align-merge`, `finalize`, `dlq`, `speaker-label` read `REDIS_URL` / `POSTGRES_URL` directly. See Task 4. |
| 7 | Service count | 12 services | **19 services**: the 8 Rust workers + gateway + `dlq-worker` + 4 model services + 5 live services + admin. |
| 8 | Dockerfiles | to be written | **Already exist** for 16 services (multi-stage, cargo-chef). Missing for `live-gateway`, `fallback-ingest`, `live-correction-worker`. |
| 9 | docker-compose.yml | to be extended | **Already complete** (16 services incl. live ASR + dlq-worker). Uses `build:` context. |
| 10 | docker-stack.yml | to be written | **Placeholder stub only** — this is the primary remaining deliverable (Task 3). |
| 11 | `docker/config/*.toml` | 13 full config files | **Placeholder stubs** (comment lines only). Nothing reads them. Reconcile to env-var config (Task 4). |

### Already Done (do NOT re-do)

- Multi-stage cargo-chef Dockerfiles for: `gateway`, all 7 stage workers, `dlq-worker`, `asr-primary`, `asr-secondary`, `asr-tertiary`, `diarization`, `asr-live-fallback`, `asr-live-fast-en`, `admin`.
- `docker/docker-compose.yml` full development stack (redis, postgres, admin, 4 model services, gateway, 7 workers, dlq-worker, 2 live ASR services).
- `scripts/fetch-models.sh` (model download).
- `/health` endpoint in: `gateway`, `dlq-worker`, `asr-secondary`, `asr-tertiary`, `diarization`, `asr-live-fallback`, `asr-primary` (Python).

### Remaining Work (the actual scope of this phase)

1. **Task 3** — full `docker/docker-stack.yml` (currently placeholder).
2. **Task 5** — `docs/airgapped-build.md`.
3. **Task 7** — `tests/smoke/deploy.sh`.
4. **Task 6** — add `/health` HTTP endpoint to the 7 workers (dlq-worker pattern) + `HEALTHCHECK` on the 7 worker Dockerfiles.
5. **Task 4** — document env-var config convention; reconcile the `REDIS_URL` vs `SAP_REDIS_URL` split; repurpose `docker/config/*.toml` as reference examples (or delete).
6. **Task 8** — Dockerfiles for `live-gateway`, `fallback-ingest`, `live-correction-worker` (only if the live-system phases are in scope).

---

## Service Inventory (reconciled)

| Service | Cargo package / binary | HTTP port (internal) | Host map | GPU | `/health` today |
|---|---|---|---|---|---|
| `gateway` | `gateway` | 3000 | 3000 | no | ✅ |
| `preprocess-worker` | `preprocess-worker` | 9101 (new) | — | no | ❌ add |
| `diarize-worker` | `diarize-worker` | 9102 (new) | — | no | ❌ add |
| `transcribe-worker` | `transcribe-worker` | 9103 (new) | — | no | ❌ add |
| `align-merge-worker` | `align-merge-worker` | 9104 (new) | — | no | ❌ add |
| `escalate-reconcile-worker` | `escalate-reconcile-worker` | 9105 (new) | — | no | ❌ add |
| `speaker-label-worker` | `speaker-label-worker` | 9106 (new) | — | no | ❌ add |
| `finalize-worker` | `finalize-worker` | 9107 (new) | — | no | ❌ add |
| `dlq-worker` | `dlq-worker` | 8090 | 8090 | no | ✅ |
| `asr-primary` | Python (vLLM) | 8000 | 8000 | yes | ✅ |
| `asr-secondary` | `asr-secondary` | 8080 | 8001 | no | ✅ |
| `asr-tertiary` | `asr-tertiary` | 8080 | 8002 | no | ✅ |
| `diarization` | `diarization` | 8080 | 8003 | no | ✅ |
| `asr-live-fallback` | `asr-live-fallback` | 8080 | 8004 | no | ✅ |
| `asr-live-fast-en` | `asr-live-fast-en` | 8080 | 8005 | no | ✅ |
| `live-gateway` | `live-gateway` | TBD | — | no | ❌ (no Dockerfile) |
| `fallback-ingest` | `fallback-ingest` | TBD | — | no | ❌ (no Dockerfile) |
| `live-correction-worker` | `live-correction-worker` | TBD | — | no | ❌ (no Dockerfile) |
| `admin` | Next.js (bun) | 3000 | 3001 | no | ✅ |

---

## Task Dependency Graph (reconciled)

```
Task 6 (worker /health + HEALTHCHECK) ─┐
Task 4 (config convention doc)          ├── Task 3 (stack) ── Task 7 (smoke)
Task 1 (remaining Dockerfiles) ────────┘
Task 5 (airgapped doc) ── parallel, independent ──────────────┘
Task 2 (compose) ── already done, verify only
```

Tasks 1, 2 are effectively done (verify + minor additions). Task 6 (health) is a prerequisite for Task 3 (stack references health ports) and Task 7 (smoke polls `/health`). Task 3 and Task 5 can proceed in parallel. Task 7 is the integration gate.

---

## Detailed Tasks

### Task 1: Dockerfiles — verify existing, add remaining + HEALTHCHECK

**Status**: Mostly done. 16 services have multi-stage cargo-chef Dockerfiles.

**Remaining work**:

1. **Add `HEALTHCHECK`** to the 7 worker Dockerfiles (they lack it): `preprocess-worker`, `diarize-worker`, `transcribe-worker`, `align-merge-worker`, `escalate-reconcile-worker`, `speaker-label-worker`, `finalize-worker`. The `HEALTHCHECK` targets the new `/health` port from Task 6:

   ```dockerfile
   HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
       CMD curl -f http://localhost:{HEALTH_PORT}/health || exit 1
   ```

   `{HEALTH_PORT}` = 9101–9107 per the inventory. Requires `curl` in the runtime stage — add it if missing (some worker runtimes only install `libssl3 ca-certificates`).

2. **Dockerfiles for 3 live services** (only if live-system phases 12–15 are in scope): `live-gateway`, `fallback-ingest`, `live-correction-worker`. Follow the `asr-live-fallback` Dockerfile pattern (cargo-chef + debian:bookworm-slim, non-root `sap` user). `live-gateway` and `fallback-ingest` expose HTTP (no GPU); `live-correction-worker` is a pure consumer (add `/health` like Task 6).

3. **Non-root user**: `asr-live-fallback` and `diarization` Dockerfiles already create a `sap` user. The other worker/gateway Dockerfiles run as root. Reconciling all images to non-root is a hardening improvement — do it opportunistically, but do **not** block on it (no behavioral impact for the smoke test).

**Verify**:

```bash
for svc in gateway preprocess-worker diarize-worker transcribe-worker \
           align-merge-worker escalate-reconcile-worker speaker-label-worker finalize-worker; do
  docker build -f "services/$svc/Dockerfile" -t "sap-$svc" .
done
docker images | grep sap- | wc -l   # expect 16+
docker inspect sap-preprocess-worker --format '{{.Config.Healthcheck.Test}}'
# expect: [CMD curl -f http://localhost:9101/health || exit 1]
```

**Category**: `unspecified-high` | **Skills**: [`programming`]

---

### Task 2: docker-compose.yml — verify existing (already complete)

**Status**: Done. `docker/docker-compose.yml` already defines the full stack: `redis`, `postgres`, `admin`, `asr-primary`, `asr-secondary`, `asr-tertiary`, `diarization`, `asr-live-fallback`, `asr-live-fast-en`, `gateway`, all 7 workers, `dlq-worker`.

**Reconciliation notes for the compose file** (apply as part of Task 3/6, not a rewrite):

1. **Worker services lack `healthcheck` blocks** in compose. After Task 6 adds `/health` to workers, add:

   ```yaml
   healthcheck:
     test: ["CMD", "curl", "-f", "http://localhost:9101/health"]
     interval: 30s
     timeout: 5s
     retries: 3
     start_period: 10s
   ```

   with the per-worker port.

2. **`depends_on` with `condition: service_healthy`** is already used for infra and model services. Workers that call a model service should also depend on it (e.g., `transcribe-worker` → `asr-primary` healthy, `diarize-worker` → `diarization` healthy, `speaker-label-worker` → postgres healthy).

3. **Config env var names** (see Task 4): the compose currently sets `REDIS_URL` and `POSTGRES_URL`. Reconcile to `SAP_REDIS_URL` / `SAP_POSTGRES_URL` for the `SapConfig`-based services, or standardize the direct-env readers. Document the final convention in Task 4 and keep compose and stack consistent.

4. **GPU services** (`asr-primary`) already declare `deploy.resources.reservations.devices` with `nvidia` driver. The sherpa-onnx services (`asr-secondary`, `asr-tertiary`, `diarization`, `asr-live-*`) are CPU-only (`use_gpu = false`) — leave them on CPU.

**Verify**:

```bash
docker compose -f docker/docker-compose.yml config --quiet
docker compose -f docker/docker-compose.yml up -d postgres redis
docker compose -f docker/docker-compose.yml ps
```

**Category**: `quick` | **Skills**: [`programming`]

---

### Task 3: docker-stack.yml — full Swarm deployment (primary deliverable)

**WHERE**: `docker/docker-stack.yml`

**HOW**: Replace the placeholder with a full stack. Mirror `docker-compose.yml` structurally (same service names, env var names, volume names, network name) but add Swarm-specific config: `deploy` blocks (replicas, restart policy, update config, placement, resources), overlay network, and GPU `generic_resources`.

Key differences from compose:

- **`deploy:`** on every service.
- **Overlay network** `sap-net` (bridge in compose).
- **No `depends_on`** — Swarm ignores it; services must tolerate missing dependencies (already handled by Phase 04 crash-handling retry logic).
- **GPU via `generic_resources`** (`discrete_resource_spec: { kind: NVIDIA-GPU, value: 1 }`) instead of compose's `deploy.resources.reservations.devices`. Only `asr-primary` is GPU in the reconciled set (sherpa services are CPU).
- **Config via env vars** (not Docker `configs`/`secrets` objects). Secrets remain available for DB password / auth secret if production hardening is desired, but the reconciled baseline uses env vars to match the existing dev compose.

```yaml
version: "3.9"

# =============================================================================
# SAP Audio Pipeline — Docker Swarm Stack
# =============================================================================
# Prerequisites:
#   docker swarm init
#   docker node update --label-add gpu=true <gpu-node>       # for GPU nodes
#   docker node update --label-add role=manager <manager>     # for infra/gateway
#
# Deploy:
#   docker stack deploy -c docker/docker-stack.yml sap
# Scale:
#   docker service scale sap_transcribe-worker=3
# Teardown:
#   docker stack rm sap
# =============================================================================

x-sap-worker-deploy: &sap-worker-deploy
  restart_policy:
    condition: on-failure
    delay: 5s
    max_attempts: 3
    window: 30s
  update_config:
    parallelism: 1
    delay: 10s
    order: start-first
  placement:
    constraints:
      - node.role == worker

services:
  # ─── Infrastructure ───────────────────────────────────────────────
  postgres:
    image: pgvector/pgvector:pg16
    networks: [sap-net]
    environment:
      POSTGRES_USER: sap
      POSTGRES_PASSWORD: sap_dev
      POSTGRES_DB: sap
    volumes:
      - sap-postgres-data:/var/lib/postgresql/data
      - /var/run/sap/migrations:/docker-entrypoint-initdb.d:ro
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 5s, max_attempts: 3, window: 30s }
      update_config: { parallelism: 1, delay: 10s, order: start-first }
      placement:
        constraints: [node.role == manager]
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U sap -d sap"]
      interval: 10s
      timeout: 5s
      retries: 5
      start_period: 10s

  redis:
    image: redis:7-alpine
    networks: [sap-net]
    volumes:
      - sap-redis-data:/data
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 5s, max_attempts: 3, window: 30s }
      update_config: { parallelism: 1, delay: 10s, order: start-first }
      placement:
        constraints: [node.role == manager]
    healthcheck:
      test: ["CMD", "redis-cli", "ping"]
      interval: 10s
      timeout: 5s
      retries: 5
      start_period: 5s

  # ─── Model Services ───────────────────────────────────────────────
  asr-primary:
    image: sap-asr-primary:latest
    networks: [sap-net]
    ports: [{ target: 8000, published: 8000, mode: host }]
    volumes:
      - sap-models:/models:ro
    environment:
      MODEL_PATH: /models/qwen3-asr-1.7b
      PORT: "8000"
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 10s, max_attempts: 3, window: 60s }
      update_config: { parallelism: 1, delay: 30s, order: start-first, failure_action: rollback }
      placement:
        constraints: [node.labels.gpu == true]
      resources:
        limits: { memory: 8G }
        reservations:
          memory: 4G
          generic_resources:
            - discrete_resource_spec: { kind: "NVIDIA-GPU", value: 1 }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8000/health"]
      interval: 30s
      timeout: 10s
      retries: 3
      start_period: 60s

  asr-secondary:
    image: sap-asr-secondary:latest
    networks: [sap-net]
    ports: [{ target: 8080, published: 8001, mode: host }]
    volumes:
      - sap-models:/models:ro
    environment:
      WHISPER_MODEL_PATH: /models/whisper-large-v3
      PORT: "8080"
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 10s, max_attempts: 3, window: 60s }
      update_config: { parallelism: 1, delay: 30s, order: start-first }
      placement:
        constraints: [node.role == worker]
      resources:
        limits: { memory: 4G }
        reservations: { memory: 2G }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8080/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 30s

  asr-tertiary:
    image: sap-asr-tertiary:latest
    networks: [sap-net]
    ports: [{ target: 8080, published: 8002, mode: host }]
    volumes:
      - sap-models:/models:ro
    environment:
      PARAKEET_MODEL_PATH: /models/parakeet-tdt
      PORT: "8080"
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 10s, max_attempts: 3, window: 60s }
      update_config: { parallelism: 1, delay: 30s, order: start-first }
      placement:
        constraints: [node.role == worker]
      resources:
        limits: { memory: 4G }
        reservations: { memory: 2G }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8080/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 30s

  diarization:
    image: sap-diarization:latest
    networks: [sap-net]
    ports: [{ target: 8080, published: 8003, mode: host }]
    volumes:
      - sap-models:/models:ro
    environment:
      SEGMENTATION_MODEL_PATH: /models/pyannote-segmentation
      EMBEDDING_MODEL_PATH: /models/3dspeaker-embedding
      PORT: "8080"
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 10s, max_attempts: 3, window: 60s }
      update_config: { parallelism: 1, delay: 30s, order: start-first }
      placement:
        constraints: [node.role == worker]
      resources:
        limits: { memory: 4G }
        reservations: { memory: 2G }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8080/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 30s

  # ─── Pipeline Workers ─────────────────────────────────────────────
  gateway:
    image: sap-gateway:latest
    networks: [sap-net]
    ports:
      - { target: 3000, published: 3000, mode: host }
    volumes:
      - sap-audio:/tmp/sap-audio
    environment:
      SAP_REDIS_URL: redis://redis:6379
      SHARED_VOLUME_PATH: /tmp/sap-audio
      PORT: "3000"
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 5s, max_attempts: 5, window: 30s }
      update_config: { parallelism: 1, delay: 10s, order: start-first, failure_action: rollback }
      placement:
        constraints: [node.role == manager]
      resources:
        limits: { memory: 512M }
        reservations: { memory: 128M }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:3000/health"]
      interval: 15s
      timeout: 5s
      retries: 3
      start_period: 10s

  preprocess-worker:
    image: sap-preprocess-worker:latest
    networks: [sap-net]
    volumes:
      - sap-audio:/tmp/sap-audio
    environment:
      SAP_REDIS_URL: redis://redis:6379
      SHARED_VOLUME_PATH: /tmp/sap-audio
      HEALTH_PORT: "9101"
    deploy: { <<: *sap-worker-deploy }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9101/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  diarize-worker:
    image: sap-diarize-worker:latest
    networks: [sap-net]
    volumes:
      - sap-audio:/tmp/sap-audio
    environment:
      SAP_REDIS_URL: redis://redis:6379
      HEALTH_PORT: "9102"
    deploy: { <<: *sap-worker-deploy }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9102/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  transcribe-worker:
    image: sap-transcribe-worker:latest
    networks: [sap-net]
    volumes:
      - sap-audio:/tmp/sap-audio
    environment:
      SAP_REDIS_URL: redis://redis:6379
      HEALTH_PORT: "9103"
    deploy:
      replicas: 2
      restart_policy: { condition: on-failure, delay: 5s, max_attempts: 3, window: 30s }
      update_config: { parallelism: 1, delay: 10s, order: start-first }
      placement:
        constraints: [node.role == worker]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9103/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  align-merge-worker:
    image: sap-align-merge-worker:latest
    networks: [sap-net]
    environment:
      REDIS_URL: redis://redis:6379
      HEALTH_PORT: "9104"
    deploy: { <<: *sap-worker-deploy }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9104/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  escalate-reconcile-worker:
    image: sap-escalate-reconcile-worker:latest
    networks: [sap-net]
    environment:
      SAP_REDIS_URL: redis://redis:6379
      HEALTH_PORT: "9105"
    deploy: { <<: *sap-worker-deploy }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9105/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  speaker-label-worker:
    image: sap-speaker-label-worker:latest
    networks: [sap-net]
    volumes:
      - sap-audio:/tmp/sap-audio
      - sap-models:/models:ro
    environment:
      REDIS_URL: redis://redis:6379
      POSTGRES_URL: postgres://sap:sap_dev@postgres:5432/sap
      SHARED_VOLUME_PATH: /tmp/sap-audio
      EMBEDDING_MODEL_PATH: /models/3dspeaker-embedding
      HEALTH_PORT: "9106"
    deploy: { <<: *sap-worker-deploy }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9106/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  finalize-worker:
    image: sap-finalize-worker:latest
    networks: [sap-net]
    environment:
      REDIS_URL: redis://redis:6379
      HEALTH_PORT: "9107"
    deploy: { <<: *sap-worker-deploy }
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9107/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  dlq-worker:
    image: sap-dlq-worker:latest
    networks: [sap-net]
    ports:
      - { target: 8090, published: 8090, mode: host }
    environment:
      REDIS_URL: redis://redis:6379
      DLQ_PORT: "8090"
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 5s, max_attempts: 3, window: 30s }
      update_config: { parallelism: 1, delay: 10s, order: start-first }
      placement:
        constraints: [node.role == worker]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8090/health"]
      interval: 10s
      timeout: 3s
      retries: 5

  # ─── Live Services ────────────────────────────────────────────────
  asr-live-fallback:
    image: sap-asr-live-fallback:latest
    networks: [sap-net]
    ports: [{ target: 8080, published: 8004, mode: host }]
    volumes:
      - sap-models:/models:ro
    environment:
      LIVE_FALLBACK_MODEL_PATH: /models/funasr-mlt-nano
      PORT: "8080"
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 10s, max_attempts: 3, window: 60s }
      update_config: { parallelism: 1, delay: 30s, order: start-first }
      placement:
        constraints: [node.role == worker]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8080/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  asr-live-fast-en:
    image: sap-asr-live-fast-en:latest
    networks: [sap-net]
    ports: [{ target: 8080, published: 8005, mode: host }]
    volumes:
      - sap-models:/models:ro
    environment:
      ZIPFORMER_EN_MODEL_PATH: /models/zipformer-en
      PORT: "8080"
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 10s, max_attempts: 3, window: 60s }
      update_config: { parallelism: 1, delay: 30s, order: start-first }
      placement:
        constraints: [node.role == worker]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8080/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s

  # ─── Admin Dashboard ──────────────────────────────────────────────
  admin:
    image: sap-admin:latest
    networks: [sap-net]
    ports:
      - { target: 3000, published: 3001, mode: host }
    environment:
      DATABASE_URL: postgresql://sap:sap_dev@postgres:5432/sap
      BETTER_AUTH_SECRET: dev-secret-change-in-prod
      BETTER_AUTH_URL: http://localhost:3001
      CORS_ORIGIN: http://localhost:3001
    deploy:
      replicas: 1
      restart_policy: { condition: on-failure, delay: 5s, max_attempts: 3, window: 30s }
      update_config: { parallelism: 1, delay: 10s, order: start-first, failure_action: rollback }
      placement:
        constraints: [node.role == manager]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:3000/api/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 15s

# ─── Named Volumes ──────────────────────────────────────────────────
volumes:
  sap-postgres-data:
    driver: local
    driver_opts: { type: none, o: bind, device: /var/lib/sap/postgres }
  sap-redis-data:
    driver: local
    driver_opts: { type: none, o: bind, device: /var/lib/sap/redis }
  sap-audio:
    driver: local
    driver_opts: { type: none, o: bind, device: /tmp/sap-audio }
  sap-models:
    driver: local
    driver_opts: { type: none, o: bind, device: /var/lib/sap/models }

# ─── Networks ───────────────────────────────────────────────────────
networks:
  sap-net:
    name: sap-net
    driver: overlay
    attachable: true
```

**Design decisions** (reconciled):

1. **Placement**: postgres, redis, gateway, admin on manager nodes; workers + CPU model services on worker nodes; `asr-primary` on `gpu=true` nodes.
2. **`transcribe-worker` replicas: 2** by default (3 ASR calls per segment); scalable via `docker service scale`.
3. **`failure_action: rollback`** on gateway, `asr-primary`, admin (critical). Workers use `start-first` without rollback.
4. **GPU only on `asr-primary`** (vLLM). sherpa-onnx services are CPU (`use_gpu = false` in their config).
5. **Env-var config, not Docker `configs`/`secrets`** — matches the dev compose and the repo's figment/env config. Docker secrets can be layered on later for production hardening without structural change.
6. **Shared `sap-audio` volume** mounted at `/tmp/sap-audio` (the repo's `SHARED_VOLUME_PATH` default), identical across gateway and workers.

**Verify**:

```bash
docker stack config -c docker/docker-stack.yml    # validates without Swarm
docker swarm init 2>/dev/null || true
docker node update --label-add gpu=true "$(hostname)" 2>/dev/null || true
docker stack deploy -c docker/docker-stack.yml sap
docker service ls --filter name=sap_
docker stack rm sap
```

**Category**: `ultrabrain` | **Skills**: [`programming`, `security-review`]

---

### Task 4: Config convention — document + reconcile env vars

**WHERE**: `docs/` (add to `deployment.md` or a new `docs/configuration.md`); `docker/config/*.toml` (repurpose or delete)

**HOW**: The repo config mechanism is **not** per-service mounted TOML. It is:

1. **`sap_core::config::SapConfig`** — reads `sap.toml` (figment) merged with `SAP_`-prefixed env vars. Fields:

   | Field | Env var | Default |
   |---|---|---|
   | `redis_url` | `SAP_REDIS_URL` | *required* |
   | `postgres_url` | `SAP_POSTGRES_URL` | `postgres://sap:sap_dev@localhost:5432/sap` |
   | `shared_volume_path` | `SAP_SHARED_VOLUME_PATH` | `/tmp/sap-audio` |
   | `max_http_wait_seconds` | `SAP_MAX_HTTP_WAIT_SECONDS` | `120` |
   | `escalation_threshold` | `SAP_ESCALATION_THRESHOLD` | `0.05` |
   | `qa_flag_threshold` | `SAP_QA_FLAG_THRESHOLD` | `0.70` |
   | `rag_cache_ttl_seconds` | `SAP_RAG_CACHE_TTL_SECONDS` | `3600` |
   | `asr_primary_url` | `SAP_ASR_PRIMARY_URL` | `http://127.0.0.1:8000` |
   | `asr_secondary_url` | `SAP_ASR_SECONDARY_URL` | `http://127.0.0.1:8001` |
   | `asr_tertiary_url` | `SAP_ASR_TERTIARY_URL` | `http://127.0.0.1:8002` |
   | `diarization_url` | `SAP_DIARIZATION_URL` | `http://127.0.0.1:8003` |

2. **Service-specific env vars** read directly via `std::env::var`: `PORT` (gateway, model services, live services), `*_MODEL_PATH`, `HEALTH_PORT` (new in Task 6).

**Known inconsistency to reconcile**: the dev compose currently sets `REDIS_URL` / `POSTGRES_URL`, but the `SapConfig`-based services (`preprocess`, `transcribe`, `diarize`, `escalate-reconcile`) read `SAP_REDIS_URL`. Only the direct-env services (`align-merge`, `finalize`, `dlq`, `speaker-label`) read `REDIS_URL`/`POSTGRES_URL`. Two options:

- **(A) Standardize on `SAP_*` env vars** — migrate `align-merge`, `finalize`, `dlq`, `speaker-label` to use `SapConfig` (or read `SAP_REDIS_URL`), update compose/stack to `SAP_*`. Cleanest, matches `sap-core`.
- **(B) Standardize on direct `REDIS_URL`/`POSTGRES_URL`** — add direct-env fallback to `SapConfig`.

**Recommendation**: (A). Update compose and stack to set `SAP_REDIS_URL` (already done in the Task 3 stack YAML above) and migrate the 4 direct-env services. This is a small code change; flag any residual mismatch in `DISCOVERIES.md`.

**`docker/config/*.toml`**: these are placeholder stubs nothing reads. Repurpose them as **documentation-only reference examples** (one commented TOML per service showing the `sap.toml` fragment it reads), or delete them. They are **not** mounted at runtime.

**Verify**:

```bash
# Env-var mapping sanity: run a SapConfig-based service with only SAP_* set
SAP_REDIS_URL=redis://localhost:6379 cargo run -p transcribe-worker -- --help 2>&1 | head -5
```

**Category**: `quick` | **Skills**: [`programming`]

---

### Task 5: Airgapped build documentation

**WHERE**: `docs/airgapped-build.md`

**HOW**: Operational guide for deploying SAP with no internet. Structure (unchanged from original — this task was correct as written):

1. **Overview** — what airgapped means for SAP; which components need internet at build time (model download, base image pull, crate resolution), which run offline (everything, by design).
2. **Prerequisites** — build machine (Docker 24+, 50GB+ disk, git); airgapped host (Docker 24+, Swarm, GPU drivers + nvidia-container-toolkit if using `asr-primary`); no egress allowed.
3. **Build Preparation** — clone at release tag; `scripts/fetch-models.sh`; build all images; `docker save` to tar; verify with checksums.
4. **Transfer** — USB / data diode / one-way SFTP; SHA256 verification; directory layout.
5. **Airgapped Deployment** — `docker load`; create Swarm labels; `docker stack deploy`; wait for health.
6. **Verification** — healthcheck audit; functional test; confirm zero outbound (iptables/firewall logs).
7. **Model Licensing Compliance** — model list + licenses (Apache-2.0, CC-BY-4.0, MIT); license file locations; attribution obligations.
8. **Troubleshooting** — missing GPU labels, unmounted bind paths, config env vars not set, secret read failures; diagnostic commands; rollback.

**Reconciliation notes**:
- Models live in `docker/models/` (gitignored) and are fetched by `scripts/fetch-models.sh`. Verify the script's model list matches the services' `*_MODEL_PATH` defaults.
- Config is env-var based (Task 4), so "airgapped config" = a set of env files, not TOML mounts. Document the `SAP_*` env var convention.
- Healthchecks are HTTP-only on localhost (Task 6) — no outbound dependency, which is what makes airgapped healthchecking work.

**Verify**: walk the doc on a test VM (per original Task 5 verify block).

**Category**: `writing` | **Skills**: [`programming`]

---

### Task 6: `/health` endpoints + Docker HEALTHCHECK on every service

**WHERE**: `services/{preprocess-worker,diarize-worker,transcribe-worker,align-merge-worker,escalate-reconcile-worker,speaker-label-worker,finalize-worker}/src/main.rs` + their Dockerfiles

**HOW**: Workers are pure Redis stream consumers with **no HTTP server**. Add a lightweight `/health` endpoint using the exact pattern already in `dlq-worker/src/main.rs`: spawn an axum server on a dedicated port, return HTTP 200, no external dependency.

```rust
// Read health port from env (default per service, 9101–9107)
let health_port: u16 = std::env::var("HEALTH_PORT")
    .ok()
    .and_then(|s| s.parse().ok())
    .unwrap_or(9101);

// Health endpoint — no external dependency, responds in <10ms
let app = axum::Router::new().route(
    "/health",
    axum::routing::get(|| async {
        axum::Json(serde_json::json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")}))
    }),
);
let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{health_port}"))
    .await
    .expect("bind health port");
tokio::spawn(async move { axum::serve(listener, app).await.ok(); });
tracing::info!(%health_port, "health endpoint started");
```

Requirements (from original Task 6, still valid):
- HTTP 200 when ready; JSON `{ status, version }`.
- No call to Redis/Postgres/model services. Tests only that the HTTP server is up.
- <10ms response; no heavy work.

**Dockerfile HEALTHCHECK** (add to each of the 7 worker Dockerfiles, plus ensure `curl` present):

```dockerfile
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:{HEALTH_PORT}/health || exit 1
```

Ports: preprocess `9101`, diarize `9102`, transcribe `9103`, align-merge `9104`, escalate-reconcile `9105`, speaker-label `9106`, finalize `9107`.

Already have `/health` (no change): `gateway` (3000), `dlq-worker` (8090), `asr-primary` (8000, Python), `asr-secondary`/`asr-tertiary`/`diarization` (8080), `asr-live-fallback` (8080), `admin` (`/api/health`).

**Verify**:

```bash
cargo build --workspace
# after stack up:
for port in 3000 9101 9102 9103 9104 9105 9106 9107 8090 8000 8001 8002 8003; do
  printf "%s: " "$port"; curl -s -o /dev/null -w "%{http_code}\n" "http://localhost:$port/health" || echo fail
done
```

**Category**: `quick` | **Skills**: [`programming`]

---

### Task 7: Stack deployment smoke test

**WHERE**: `tests/smoke/deploy.sh`

**HOW**: Bash smoke test covering: (1) healthcheck audit across all services, (2) end-to-end job submission + polling + result validation, (3) admin dashboard reachability, (4) config mount/env verification. Use the reconciled ports and env convention.

```bash
#!/usr/bin/env bash
# SAP Stack Deployment Smoke Test
# Usage:
#   bash tests/smoke/deploy.sh                    # default: docker compose
#   bash tests/smoke/deploy.sh --swarm            # against Swarm stack
#
# Prerequisites: stack deployed + healthy; curl, jq installed;
#   test audio at tests/e2e/fixtures/sample_audio.wav

set -euo pipefail

GATEWAY_URL="${SAP_GATEWAY_URL:-http://localhost:3000}"
ADMIN_URL="${SAP_ADMIN_URL:-http://localhost:3001}"
TEST_AUDIO="${SAP_TEST_AUDIO:-tests/e2e/fixtures/sample_audio.wav}"
TIMEOUT_JOB=120
POLL_INTERVAL=5

RED='\033[0;31m'; GREEN='\033[0;32m'; NC='\033[0m'
pass_count=0; fail_count=0
pass() { echo -e "${GREEN}[PASS]${NC} $1"; pass_count=$((pass_count + 1)); }
fail() { echo -e "${RED}[FAIL]${NC} $1"; fail_count=$((fail_count + 1)); }

echo "=== Phase 1: Healthcheck Audit ==="
# Reconciled port → path → name
HEALTH_ENDPOINTS=(
  "3000:/health:gateway"
  "9101:/health:preprocess-worker"
  "9102:/health:diarize-worker"
  "9103:/health:transcribe-worker"
  "9104:/health:align-merge-worker"
  "9105:/health:escalate-reconcile-worker"
  "9106:/health:speaker-label-worker"
  "9107:/health:finalize-worker"
  "8090:/health:dlq-worker"
  "8000:/health:asr-primary"
  "8001:/health:asr-secondary"
  "8002:/health:asr-tertiary"
  "8003:/health:diarization"
  "8004:/health:asr-live-fallback"
  "8005:/health:asr-live-fast-en"
)
for entry in "${HEALTH_ENDPOINTS[@]}"; do
  IFS=':' read -r port path name <<< "$entry"
  code=$(curl -s -o /dev/null -w "%{http_code}" "http://localhost:${port}${path}" --max-time 5 2>/dev/null || echo 000)
  [ "$code" = "200" ] && pass "$name → 200" || fail "$name → $code"
done

admin_health=$(curl -s "$ADMIN_URL/api/health" --max-time 5 2>/dev/null || echo '{"status":"error"}')
echo "$admin_health" | jq -e '.status == "ok"' >/dev/null 2>&1 \
  && pass "admin → ok" || fail "admin → $(echo "$admin_health" | head -c 80)"

echo "=== Phase 2: End-to-End Pipeline Test ==="
[ -f "$TEST_AUDIO" ] && pass "audio fixture exists" || fail "missing $TEST_AUDIO"

submit=$(curl -s -X POST "$GATEWAY_URL/jobs" \
  -F "audio=@$TEST_AUDIO" \
  -F "webhook_url=http://localhost:9999/callback" --max-time 30 2>/dev/null)
job_id=$(echo "$submit" | jq -r '.jobId // empty')
[ -n "$job_id" ] && pass "job submitted: $job_id" || { fail "submit failed: $(echo "$submit" | head -c 200)"; exit 1; }

echo "Polling job $job_id (timeout ${TIMEOUT_JOB}s)..."
elapsed=0; job_status="pending"
while [ "$elapsed" -lt "$TIMEOUT_JOB" ]; do
  resp=$(curl -s "$GATEWAY_URL/jobs/$job_id" --max-time 5 2>/dev/null || echo '{}')
  job_status=$(echo "$resp" | jq -r '.status // "unknown"')
  case "$job_status" in
    completed) pass "job completed in ${elapsed}s"; break ;;
    failed) fail "job failed: $(echo "$resp" | jq -r '.errorMessage // "unknown"')"; break ;;
    *) sleep "$POLL_INTERVAL"; elapsed=$((elapsed + POLL_INTERVAL)) ;;
  esac
done
[ "$job_status" = "completed" ] || fail "job not completed (status: $job_status)"

echo "=== Phase 3: Result Validation ==="
result=$(curl -s "$GATEWAY_URL/jobs/$job_id/result" --max-time 10 2>/dev/null || echo '{}')
echo "$result" | jq -e '.segments | type == "array"' >/dev/null 2>&1 \
  && pass "result has segments ($(echo "$result" | jq '.segments | length'))" \
  || fail "result missing segments"
echo "$result" | jq -e '.text | type == "string"' >/dev/null 2>&1 \
  && pass "result has text" || fail "result missing text"

echo "=== Phase 4: Admin Dashboard ==="
jobs_list=$(curl -s "$ADMIN_URL/api/trpc/jobs.list" --max-time 5 2>/dev/null || echo '{}')
echo "$jobs_list" | jq -e '.result.data' >/dev/null 2>&1 \
  && pass "admin jobs.list ok" || fail "admin jobs.list unreachable"

echo ""
echo "Passed: $pass_count | Failed: $fail_count"
[ "$fail_count" -eq 0 ]
```

**Verify**:

```bash
docker compose -f docker/docker-compose.yml up -d
sleep 30
bash tests/smoke/deploy.sh          # expect all pass, exit 0
docker stack deploy -c docker/docker-stack.yml sap
sleep 60
bash tests/smoke/deploy.sh --swarm
```

**Category**: `deep` | **Skills**: [`programming`, `debugging`]

---

### Task 8 / 9: Live services (partial — only if live phases in scope)

**WHERE**: `services/{live-gateway,fallback-ingest,live-correction-worker}/Dockerfile`

**HOW**: These 3 live services have `src/` but no Dockerfile. They belong to live-system phases (12–15). Only add their Dockerfiles here if the live phases are being containerized as part of this phase; otherwise defer. `asr-live-fallback` and `asr-live-fast-en` already have Dockerfiles and are already in compose + the reconciled stack.

- `live-gateway`: HTTP (POST `/v1/live-sessions`, submit-for-processing) + WebSocket. No GPU. Mount `sap-audio` for dual-tee recording.
- `fallback-ingest`: HTTP only. No GPU. Mount `sap-audio`.
- `live-correction-worker`: pure Redis pub/sub consumer. No GPU. Add `/health` (Task 6 pattern).

Follow the `asr-live-fallback` Dockerfile pattern (cargo-chef, debian:bookworm-slim, non-root `sap` user).

**Category**: `unspecified-high` | **Skills**: [`programming`]

---

## Acceptance Criteria (reconciled)

- [ ] `docker compose up` starts the full stack (infra + admin + model services + workers + dlq + live ASR)
- [ ] `docker stack config -c docker/docker-stack.yml` validates; `docker stack deploy` succeeds if Swarm available
- [ ] All services have `/health` (or `/api/health`) returning 200 with no external dependency
- [ ] All Dockerfiles use multi-stage builds (builder + slim runtime); cargo-chef for Rust
- [ ] `asr-primary` declares GPU correctly (`generic_resources` in stack, `devices` in compose); sherpa services on CPU
- [ ] Shared `sap-audio` volume mounted identically on gateway + all workers (`/tmp/sap-audio`)
- [ ] Config via `sap.toml` + `SAP_*` env vars, not baked; changing config does not require rebuild
- [ ] `docs/airgapped-build.md` complete (no runtime external calls)
- [ ] `docker-compose.yml` and `docker-stack.yml` structurally consistent (same names, ports, env vars, volumes)
- [ ] Restart policies `on-failure` with backoff; `failure_action: rollback` on critical services

---

## Commit Strategy

Branch: `phase-10-container`

1. `feat(health): add /health endpoint + Docker HEALTHCHECK to all worker services`
   - 7 workers get axum `/health` (dlq-worker pattern) + HEALTHCHECK
2. `feat(docker): add docker-stack.yml for Swarm deployment`
   - Full stack: infra + model + workers + dlq + live ASR + admin
   - Overlay network, placement constraints, GPU `generic_resources`
3. `docs: add airgapped build process documentation`
4. `test(smoke): add stack deployment smoke test`
5. `feat(config): document sap.toml + SAP_* env convention; reconcile REDIS_URL split`
   - Repurpose `docker/config/*.toml` stubs as reference examples (or delete)
6. *(optional, if live phases in scope)* `feat(docker): add Dockerfiles for live-gateway, fallback-ingest, live-correction-worker`

---

## Notes / Known Issues to Record in DISCOVERIES.md

- Config loading is **inconsistent** across services (`SapConfig` vs direct `REDIS_URL` env). Resolved per Task 4 recommendation (A).
- Worker health ports `9101`–`9107` are **new** — they did not exist before this phase.
- `docker/config/*.toml` stubs predate the env-var config decision and are unused; do not mount them.
- `asr-primary` is the **only** GPU service in the reconciled baseline; sherpa-onnx services run CPU.
