# Phase 10: Containerization, Docker Compose, Swarm Stack, Airgapped Build

**Goal**: Every service containerized with proper multi-stage Dockerfiles. docker-compose.yml (local dev) and docker-stack.yml (Swarm deploy) structurally in sync. Airgapped build process documented end to end. Config files mounted, never baked. Healthchecks on every service, no external network dependency.

**Dependencies**: Phase 02 (all model service Dockerfiles), Phase 08 (speaker labeling complete), Phase 09 (admin dashboard Dockerfile), Phase 01 (docker infra stubs).

**Estimated time**: 8-10 hours (Dockerfiles are mechanical; compose/stack integration + airgapped doc + smoke test need careful wiring).

---

## What This Phase Produces

```
services/
├── gateway/Dockerfile
├── preprocess-worker/Dockerfile
├── diarize-worker/Dockerfile
├── transcribe-worker/Dockerfile
├── align-merge-worker/Dockerfile
├── escalate-reconcile-worker/Dockerfile
├── speaker-label-worker/Dockerfile
├── finalize-worker/Dockerfile
├── asr-secondary/Dockerfile          (extended for GPU variant)
├── asr-tertiary/Dockerfile           (extended for GPU variant)
├── asr-primary/Dockerfile            (extended, healthcheck added)
└── diarization/Dockerfile            (extended, healthcheck added)

docker/
├── docker-compose.yml                (full 15+ service stack, local dev)
├── docker-stack.yml                  (Swarm deploy with GPU, secrets, overlay net)
├── config/
│   ├── gateway.toml
│   ├── preprocess.toml
│   ├── diarize.toml
│   ├── transcribe.toml
│   ├── align-merge.toml
│   ├── escalate-reconcile.toml
│   ├── speaker-label.toml
│   ├── finalize.toml
│   ├── asr-secondary.toml
│   ├── asr-tertiary.toml
│   ├── asr-primary.toml
│   ├── diarization.toml
│   └── admin.toml

docs/
└── airgapped-build.md

tests/smoke/
└── deploy.sh                         (or tests/smoke/deploy.rs)
```

---

## Task Dependency Graph

```
Task 1 (Dockerfiles) ─────────────────────┐
Task 6 (Healthchecks) ── depends on Task 1 │
                                            ├── Task 2 (compose) ──┐
Task 4 (Config files) ────────────────────┘                      │
                                                                  ├── Task 7 (smoke test)
Task 3 (stack) ── depends on Task 2                               │
                                                                  │
Task 5 (airgapped doc) ── parallel, independent ──────────────────┘
```

Tasks 1+6+4 are the foundation. Task 2 wires them together. Task 3 extends compose into Swarm. Task 5 is documentation and can run in parallel with everything. Task 7 is the integration gate.

---

## Detailed Tasks

### Task 1: Per-service Dockerfiles for all services

**WHERE**: `services/{gateway,preprocess-worker,diarize-worker,transcribe-worker,align-merge-worker,escalate-reconcile-worker,speaker-label-worker,finalize-worker}/Dockerfile`

**HOW**:

Every Rust worker Dockerfile follows the same two-stage pattern. Builder stage compiles from source with cached dependencies. Runtime stage is a minimal Debian image with only the binary and runtime deps.

#### Rust Worker Dockerfile Template

```dockerfile
# Stage 1: Builder
FROM rust:1.85-bookworm AS builder

# Install cargo-chef for dependency caching
RUN cargo install cargo-chef --locked

WORKDIR /build

# Copy workspace manifests
COPY Cargo.toml Cargo.lock ./
COPY crates/sap-core/Cargo.toml crates/sap-core/
COPY crates/sap-redis/Cargo.toml crates/sap-redis/
COPY crates/sap-audio/Cargo.toml crates/sap-audio/
COPY crates/sap-model/Cargo.toml crates/sap-model/
COPY crates/sap-queue/Cargo.toml crates/sap-queue/

# Prepare dependency recipe (cargo chef)
RUN cargo chef prepare --recipe-path recipe.json

# Build dependencies (cached layer)
COPY crates/sap-core/src crates/sap-core/src/
COPY crates/sap-redis/src crates/sap-redis/src/
COPY crates/sap-audio/src crates/sap-audio/src/
COPY crates/sap-model/src crates/sap-model/src/
COPY crates/sap-queue/src crates/sap-queue/src/

# Copy service-specific Cargo.toml
COPY services/{SERVICE_NAME}/Cargo.toml services/{SERVICE_NAME}/

RUN cargo chef cook --release --recipe-path recipe.json -p {SERVICE_NAME}

# Build the service binary
COPY services/{SERVICE_NAME}/src services/{SERVICE_NAME}/src/
RUN cargo build --release -p {SERVICE_NAME}

# Stage 2: Runtime
FROM debian:bookworm-slim AS runtime

# Install runtime dependencies
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    libasound2 \
    curl \
    && rm -rf /var/lib/apt/lists/*

# Create non-root user
RUN useradd --create-home --shell /bin/bash sap

# Copy binary
COPY --from=builder /build/target/release/{SERVICE_NAME} /usr/local/bin/{SERVICE_NAME}

# Create config and data directories
RUN mkdir -p /etc/sap /data/audio && chown -R sap:sap /etc/sap /data/audio

USER sap
WORKDIR /data/audio

EXPOSE {PORT}

# Healthcheck (see Task 6)
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:{PORT}/health || exit 1

ENV RUST_LOG=info

CMD ["/usr/local/bin/{SERVICE_NAME}"]
```

Service-specific values:

| Service | PORT | Notes |
|---|---|---|
| gateway | 8080 | Also exposes admin port if needed |
| preprocess-worker | 9101 | Internal only |
| diarize-worker | 9102 | Internal only |
| transcribe-worker | 9103 | Internal only |
| align-merge-worker | 9104 | Internal only |
| escalate-reconcile-worker | 9105 | Internal only |
| speaker-label-worker | 9106 | Internal only |
| finalize-worker | 9107 | Internal only |

Each `{SERVICE_NAME}` is the Cargo package name: `sap-gateway`, `sap-preprocess-worker`, `sap-diarize-worker`, `sap-transcribe-worker`, `sap-align-merge-worker`, `sap-escalate-reconcile-worker`, `sap-speaker-label-worker`, `sap-finalize-worker`.

The binary name at `/usr/local/bin/` uses the kebab-case service name for consistency: `sap-gateway`, `sap-preprocess-worker`, etc.

#### GPU Service Dockerfiles (existing from Phase 02, extended)

**asr-secondary and asr-tertiary** (`services/asr-secondary/Dockerfile`, `services/asr-tertiary/Dockerfile`):

These were built in Phase 02. Extend them with:
- HEALTHCHECK instruction (see Task 6)
- GPU variant: `FROM nvidia/cuda:12.4-runtime-ubuntu22.04` as the runtime base when GPU present
- Environment marker `ENV SAP_GPU_ENABLED=true` on GPU variant
- The builder stage remains CPU-only (no GPU needed for Rust compilation)

GPU variant runtime stage pattern:

```dockerfile
# GPU runtime variant (nvidia/cuda base)
FROM nvidia/cuda:12.4-runtime-ubuntu22.04 AS runtime-gpu

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    libasound2 \
    curl \
    && rm -rf /var/lib/apt/lists/*

RUN useradd --create-home --shell /bin/bash sap

COPY --from=builder /build/target/release/{SERVICE_NAME} /usr/local/bin/
# Copy ONNX model files into image (baked for airgapped deploy)
COPY docker/models/{model-name}/ /models/{model-name}/

RUN mkdir -p /etc/sap /data/audio && chown -R sap:sap /etc/sap /data/audio

USER sap
WORKDIR /data/audio

EXPOSE {PORT}

ENV RUST_LOG=info
ENV SAP_GPU_ENABLED=true

HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD curl -f http://localhost:{PORT}/health || exit 1

CMD ["/usr/local/bin/{SERVICE_NAME}"]
```

**asr-primary** (`services/asr-primary/Dockerfile`):

Built in Phase 02 with `nvidia/cuda:12.4-runtime-ubuntu22.04`. Extend with:
- HEALTHCHECK: `CMD curl -f http://localhost:8000/health || exit 1` (30s start period for model loading)
- Ensure `/health` endpoint returns `{ status: "ok", model_loaded: true }` (verify in Task 6)

**diarization** (`services/diarization/Dockerfile`):

Built in Phase 02. Same GPU pattern as asr-secondary. Extend with:
- HEALTHCHECK
- GPU flag if running with sherpa-onnx CUDA backend

#### Dockerignore for Each Service

Each `services/*/Dockerfile` needs a `.dockerignore` in the build context root (the repo root, since we build from there for workspace Cargo resolution). The root `.dockerignore` from Phase 01 should already exclude `target/`, `node_modules/`, `docker/models/`. Verify it includes:

```
target/
node_modules/
docker/models/
.git/
**/*.md
**/tests/
```

**Category**: `unspecified-high` | **Skills**: [`programming`]

**Verify**:
```bash
# Build every service image
for svc in gateway preprocess-worker diarize-worker transcribe-worker \
           align-merge-worker escalate-reconcile-worker speaker-label-worker finalize-worker; do
  docker build -f "services/$svc/Dockerfile" -t "sap-$svc" .
done

# Build GPU services
docker build -f services/asr-secondary/Dockerfile -t sap-asr-secondary .
docker build -f services/asr-tertiary/Dockerfile -t sap-asr-tertiary .
docker build -f services/asr-primary/Dockerfile -t sap-asr-primary .
docker build -f services/diarization/Dockerfile -t sap-diarization .

# Verify images exist and are sane
docker images | grep sap- | wc -l  # should be 12+
docker run --rm sap-gateway --version  # should print version and exit cleanly
```

---

### Task 2: docker-compose.yml — full development stack

**WHERE**: `docker/docker-compose.yml` (extend from Phase 01 stub)

**HOW**:

The Phase 01 stub defined redis and postgres. This task adds all 12+ application services. The compose file must cover local development: no Swarm-specific config, GPU services use `deploy.resources.reservations.devices`, all services on a shared bridge network, volumes for audio data and config.

```yaml
version: "3.9"

# =============================================================================
# SAP Audio Pipeline — Development Compose Stack
# =============================================================================
# Usage:
#   docker compose -f docker/docker-compose.yml up -d          # start all
#   docker compose -f docker/docker-compose.yml up -d gateway  # start gateway + deps
#   docker compose -f docker/docker-compose.yml down -v        # teardown + volumes
#
# GPU services require nvidia-container-runtime installed on host.
# Set COMPOSE_PROFILES=gpu to include GPU-dependent services.
# =============================================================================

services:
  # ─── Infrastructure ───────────────────────────────────────────────

  postgres:
    image: pgvector/pgvector:pg16
    container_name: sap-postgres
    restart: unless-stopped
    environment:
      POSTGRES_USER: sap
      POSTGRES_PASSWORD: sap-dev
      POSTGRES_DB: sap
    ports:
      - "5432:5432"
    volumes:
      - sap-postgres-data:/var/lib/postgresql/data
      - ../migrations:/docker-entrypoint-initdb.d:ro
    networks:
      - sap-net
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U sap -d sap"]
      interval: 10s
      timeout: 5s
      retries: 5
      start_period: 10s

  redis:
    image: redis:7-alpine
    container_name: sap-redis
    restart: unless-stopped
    ports:
      - "6379:6379"
    volumes:
      - sap-redis-data:/data
    networks:
      - sap-net
    healthcheck:
      test: ["CMD", "redis-cli", "ping"]
      interval: 10s
      timeout: 5s
      retries: 5
      start_period: 5s

  # ─── Model Services ───────────────────────────────────────────────

  asr-primary:
    image: sap-asr-primary:latest
    container_name: sap-asr-primary
    restart: unless-stopped
    ports:
      - "8000:8000"
    volumes:
      - sap-models:/models:ro
      - ./config/asr-primary.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    profiles:
      - gpu
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
              count: 1
              capabilities: [gpu]
    healthcheck: &healthcheck-model
      test: ["CMD", "curl", "-f", "http://localhost:8000/health"]
      interval: 30s
      timeout: 10s
      retries: 3
      start_period: 60s
    environment:
      MODEL_PATH: /models/qwen3-asr-1.7b

  asr-secondary:
    image: sap-asr-secondary:latest
    container_name: sap-asr-secondary
    restart: unless-stopped
    ports:
      - "8001:8001"
    volumes:
      - sap-models:/models:ro
      - ./config/asr-secondary.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    profiles:
      - gpu
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
              count: 1
              capabilities: [gpu]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8001/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 30s
    environment:
      WHISPER_MODEL_PATH: /models/whisper-large-v3
      RUST_LOG: info

  asr-tertiary:
    image: sap-asr-tertiary:latest
    container_name: sap-asr-tertiary
    restart: unless-stopped
    ports:
      - "8002:8002"
    volumes:
      - sap-models:/models:ro
      - ./config/asr-tertiary.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    profiles:
      - gpu
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
              count: 1
              capabilities: [gpu]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8002/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 30s
    environment:
      PARAKEET_MODEL_PATH: /models/parakeet-tdt
      RUST_LOG: info

  diarization:
    image: sap-diarization:latest
    container_name: sap-diarization
    restart: unless-stopped
    ports:
      - "8003:8003"
    volumes:
      - sap-models:/models:ro
      - ./config/diarization.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    profiles:
      - gpu
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
              count: 1
              capabilities: [gpu]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8003/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 30s
    environment:
      PYANNOTE_MODEL_PATH: /models/pyannote-segmentation
      SPEAKER_EMBEDDING_PATH: /models/3dspeaker-embedding
      RUST_LOG: info

  # ─── Pipeline Workers ─────────────────────────────────────────────

  gateway:
    image: sap-gateway:latest
    container_name: sap-gateway
    restart: unless-stopped
    ports:
      - "8080:8080"
      - "3000:3000"   # optional admin dashboard proxy
    volumes:
      - sap-audio:/data/audio
      - ./config/gateway.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      postgres:
        condition: service_healthy
      redis:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:8080/health"]
      interval: 15s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      DATABASE_URL: postgres://sap:sap-dev@postgres:5432/sap
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  preprocess-worker:
    image: sap-preprocess-worker:latest
    container_name: sap-preprocess-worker
    restart: unless-stopped
    volumes:
      - sap-audio:/data/audio
      - ./config/preprocess.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      postgres:
        condition: service_healthy
      redis:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9101/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  diarize-worker:
    image: sap-diarize-worker:latest
    container_name: sap-diarize-worker
    restart: unless-stopped
    volumes:
      - sap-audio:/data/audio
      - ./config/diarize.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      redis:
        condition: service_healthy
      diarization:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9102/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      DIARIZATION_URL: http://diarization:8003
      RUST_LOG: info

  transcribe-worker:
    image: sap-transcribe-worker:latest
    container_name: sap-transcribe-worker
    restart: unless-stopped
    volumes:
      - sap-audio:/data/audio
      - ./config/transcribe.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      redis:
        condition: service_healthy
      asr-primary:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9103/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      ASR_PRIMARY_URL: http://asr-primary:8000
      ASR_SECONDARY_URL: http://asr-secondary:8001
      ASR_TERTIARY_URL: http://asr-tertiary:8002
      RUST_LOG: info

  align-merge-worker:
    image: sap-align-merge-worker:latest
    container_name: sap-align-merge-worker
    restart: unless-stopped
    volumes:
      - sap-audio:/data/audio
      - ./config/align-merge.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      redis:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9104/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  escalate-reconcile-worker:
    image: sap-escalate-reconcile-worker:latest
    container_name: sap-escalate-reconcile-worker
    restart: unless-stopped
    volumes:
      - sap-audio:/data/audio
      - ./config/escalate-reconcile.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      redis:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9105/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  speaker-label-worker:
    image: sap-speaker-label-worker:latest
    container_name: sap-speaker-label-worker
    restart: unless-stopped
    volumes:
      - sap-audio:/data/audio
      - ./config/speaker-label.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      postgres:
        condition: service_healthy
      redis:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9106/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      DATABASE_URL: postgres://sap:sap-dev@postgres:5432/sap
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  finalize-worker:
    image: sap-finalize-worker:latest
    container_name: sap-finalize-worker
    restart: unless-stopped
    volumes:
      - sap-audio:/data/audio
      - ./config/finalize.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      postgres:
        condition: service_healthy
      redis:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9107/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      DATABASE_URL: postgres://sap:sap-dev@postgres:5432/sap
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  # ─── Admin Dashboard ──────────────────────────────────────────────

  admin:
    image: sap-admin:latest
    container_name: sap-admin
    restart: unless-stopped
    ports:
      - "3000:3000"
    volumes:
      - ./config/admin.toml:/etc/sap/config.toml:ro
    networks:
      - sap-net
    depends_on:
      postgres:
        condition: service_healthy
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:3000/api/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 15s
    environment:
      DATABASE_URL: postgres://sap:sap-dev@postgres:5432/sap
      BETTER_AUTH_SECRET: dev-secret-change-in-prod
      NODE_ENV: development

# ─── Named Volumes ──────────────────────────────────────────────────

volumes:
  sap-postgres-data:
    name: sap-postgres-data
  sap-redis-data:
    name: sap-redis-data
  sap-audio:
    name: sap-audio
  sap-models:
    name: sap-models

# ─── Networks ───────────────────────────────────────────────────────

networks:
  sap-net:
    name: sap-net
    driver: bridge
```

**Design decisions in this compose file:**

1. **`profiles: [gpu]` on model services**: Local dev machines without GPUs start only infra + workers. GPU services skipped unless `COMPOSE_PROFILES=gpu` set. Workers that depend on GPU services also skipped in CPU-only profile. To iterate on worker code without GPU, start: `docker compose --profile gpu up -d asr-primary asr-secondary asr-tertiary diarization` first, then `docker compose up -d` for workers.

2. **`depends_on` with `condition: service_healthy`**: Workers wait for their dependencies to pass healthcheck before starting. Prevents startup race where workers fail because Redis is not yet accepting connections. Postgres and Redis use native CLI healthchecks. Application services use `/health` HTTP checks.

3. **No host port mappings for workers**: Workers (9101-9107) communicate only over the internal `sap-net` network. Only gateway (8080, 3000) and model services (8000-8003) expose ports to the host for direct testing.

4. **Shared `sap-audio` volume**: All workers and gateway mount the same named volume at `/data/audio`. Gateway writes uploaded audio files. Workers read them. Finalize worker writes results. This volume is the pipeline's shared filesystem.

5. **`sap-models` volume read-only**: Model weights are large and shared across GPU services. Mounted read-only to prevent accidental modification. In production, this would be a bind mount to an NFS share.

6. **Config files bind-mounted**: Each service mounts its config from `docker/config/{service}.toml` (see Task 4). Changing a config and restarting the container picks up the new values without a rebuild.

7. **`restart: unless-stopped`**: Workers restart if they crash, but don't restart if explicitly stopped. On-failure with backoff is used in the Swarm stack (Task 3). For local dev, `unless-stopped` is simpler.

8. **Structural consistency with docker-stack.yml**: Service names, volume names, network name, config mount paths, environment variable names are identical between compose and stack files. This ensures behavior parity between dev and production.

**Category**: `unspecified-high` | **Skills**: [`programming`, `debugging`]

**Verify**:
```bash
# Validate compose syntax
docker compose -f docker/docker-compose.yml config --quiet

# Start infrastructure only
docker compose -f docker/docker-compose.yml up -d postgres redis
docker compose -f docker/docker-compose.yml ps  # postgres + redis healthy

# Start full stack (with GPU services if available)
docker compose -f docker/docker-compose.yml --profile gpu up -d
docker compose -f docker/docker-compose.yml ps  # all 15+ services

# Verify gateway responds
curl -s http://localhost:8080/health | jq .
# Expect: { "status": "ok", "version": "..." }

# Trigger a passthrough job
curl -X POST http://localhost:8080/jobs \
  -F "audio=@test.wav" \
  -F "webhook_url=http://localhost:9999/callback"
# Expect: 202 Accepted with jobId

# Tear down
docker compose -f docker/docker-compose.yml down -v
```

---

### Task 3: docker-stack.yml — Swarm deployment

**WHERE**: `docker/docker-stack.yml`

**HOW**:

The stack file mirrors docker-compose.yml structurally but adds Swarm-specific configuration: replica counts, restart policies with backoff, rolling update config, placement constraints for GPU and manager nodes, overlay networking, Docker configs and secrets.

Key differences from docker-compose.yml:
- **`deploy:` sections** on every service (replicas, restart_policy, update_config, placement, resources)
- **`configs:`** top-level section instead of bind mounts for config files
- **`secrets:`** for sensitive values (DB password, auth secret)
- **`networks:`** uses overlay driver instead of bridge
- **No `depends_on`** (Swarm does not support it; services must handle missing dependencies gracefully with retries)
- **`ports:` with `mode: host` or no mode for ingress mesh routing**
- **GPU services use `generic_resources`** instead of `deploy.resources.reservations.devices`

```yaml
version: "3.9"

# =============================================================================
# SAP Audio Pipeline — Docker Swarm Stack
# =============================================================================
# Prerequisites:
#   docker swarm init
#   docker node update --label-add gpu=true <gpu-node>       # for GPU nodes
#   docker node update --label-add role=manager <manager>     # for gateway
#   docker secret create sap_db_password ./secrets/db_password.txt
#   docker secret create sap_auth_secret ./secrets/auth_secret.txt
#   # Create configs:
#   for f in docker/config/*.toml; do
#     name=sap_$(basename "$f" .toml | tr - _)_config
#     docker config create "$name" "$f"
#   done
#
# Deploy:
#   docker stack deploy -c docker/docker-stack.yml sap
#
# Scale:
#   docker service scale sap_transcribe-worker=3
#
# Teardown:
#   docker stack rm sap
# =============================================================================

services:
  # ─── Infrastructure ───────────────────────────────────────────────

  postgres:
    image: pgvector/pgvector:pg16
    networks:
      - sap-net
    environment:
      POSTGRES_USER: sap
      POSTGRES_PASSWORD_FILE: /run/secrets/sap_db_password
      POSTGRES_DB: sap
    volumes:
      - sap-postgres-data:/var/lib/postgresql/data
      - /var/run/sap/migrations:/docker-entrypoint-initdb.d:ro
    secrets:
      - sap_db_password
    deploy:
      replicas: 1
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
          - node.role == manager
    healthcheck: &healthcheck-postgres
      test: ["CMD-SHELL", "pg_isready -U sap -d sap"]
      interval: 10s
      timeout: 5s
      retries: 5
      start_period: 10s

  redis:
    image: redis:7-alpine
    networks:
      - sap-net
    volumes:
      - sap-redis-data:/data
    deploy:
      replicas: 1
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
          - node.role == manager
    healthcheck: &healthcheck-redis
      test: ["CMD", "redis-cli", "ping"]
      interval: 10s
      timeout: 5s
      retries: 5
      start_period: 5s

  # ─── Model Services ───────────────────────────────────────────────
  # GPU services are placed only on nodes labeled gpu=true.
  # Scale independently. Primary ASR is always at least 1 replica.
  # Secondary/tertiary/diarization can be 0 if not needed.

  asr-primary:
    image: sap-asr-primary:latest
    networks:
      - sap-net
    ports:
      - target: 8000
        published: 8000
        mode: host
    configs:
      - source: sap_asr_primary_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-models:/models:ro
    deploy:
      replicas: 1
      restart_policy:
        condition: on-failure
        delay: 10s
        max_attempts: 3
        window: 60s
      update_config:
        parallelism: 1
        delay: 30s
        order: start-first
        failure_action: rollback
      placement:
        constraints:
          - node.labels.gpu == true
      resources:
        limits:
          memory: 8G
        reservations:
          memory: 4G
          generic_resources:
            - discrete_resource_spec:
                kind: "NVIDIA-GPU"
                value: 1
    healthcheck: &healthcheck-asr-primary
      test: ["CMD", "curl", "-f", "http://localhost:8000/health"]
      interval: 30s
      timeout: 10s
      retries: 3
      start_period: 60s
    environment:
      MODEL_PATH: /models/qwen3-asr-1.7b

  asr-secondary:
    image: sap-asr-secondary:latest
    networks:
      - sap-net
    ports:
      - target: 8001
        published: 8001
        mode: host
    configs:
      - source: sap_asr_secondary_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-models:/models:ro
    deploy:
      replicas: 1
      restart_policy:
        condition: on-failure
        delay: 10s
        max_attempts: 3
        window: 60s
      update_config:
        parallelism: 1
        delay: 30s
        order: start-first
        failure_action: rollback
      placement:
        constraints:
          - node.labels.gpu == true
      resources:
        limits:
          memory: 6G
        reservations:
          memory: 2G
          generic_resources:
            - discrete_resource_spec:
                kind: "NVIDIA-GPU"
                value: 1
    healthcheck: &healthcheck-asr-secondary
      test: ["CMD", "curl", "-f", "http://localhost:8001/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 45s
    environment:
      WHISPER_MODEL_PATH: /models/whisper-large-v3
      RUST_LOG: info

  asr-tertiary:
    image: sap-asr-tertiary:latest
    networks:
      - sap-net
    ports:
      - target: 8002
        published: 8002
        mode: host
    configs:
      - source: sap_asr_tertiary_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-models:/models:ro
    deploy:
      replicas: 1
      restart_policy:
        condition: on-failure
        delay: 10s
        max_attempts: 3
        window: 60s
      update_config:
        parallelism: 1
        delay: 30s
        order: start-first
        failure_action: rollback
      placement:
        constraints:
          - node.labels.gpu == true
      resources:
        limits:
          memory: 6G
        reservations:
          memory: 2G
          generic_resources:
            - discrete_resource_spec:
                kind: "NVIDIA-GPU"
                value: 1
    healthcheck: &healthcheck-asr-tertiary
      test: ["CMD", "curl", "-f", "http://localhost:8002/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 45s
    environment:
      PARAKEET_MODEL_PATH: /models/parakeet-tdt
      RUST_LOG: info

  diarization:
    image: sap-diarization:latest
    networks:
      - sap-net
    ports:
      - target: 8003
        published: 8003
        mode: host
    configs:
      - source: sap_diarization_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-models:/models:ro
    deploy:
      replicas: 1
      restart_policy:
        condition: on-failure
        delay: 10s
        max_attempts: 3
        window: 60s
      update_config:
        parallelism: 1
        delay: 30s
        order: start-first
        failure_action: rollback
      placement:
        constraints:
          - node.labels.gpu == true
      resources:
        limits:
          memory: 4G
        reservations:
          memory: 2G
          generic_resources:
            - discrete_resource_spec:
                kind: "NVIDIA-GPU"
                value: 1
    healthcheck: &healthcheck-diarization
      test: ["CMD", "curl", "-f", "http://localhost:8003/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 45s
    environment:
      PYANNOTE_MODEL_PATH: /models/pyannote-segmentation
      SPEAKER_EMBEDDING_PATH: /models/3dspeaker-embedding
      RUST_LOG: info

  # ─── Pipeline Workers ─────────────────────────────────────────────

  gateway:
    image: sap-gateway:latest
    networks:
      - sap-net
    ports:
      - target: 8080
        published: 8080
        mode: host
      - target: 3000
        published: 3000
        mode: host
    configs:
      - source: sap_gateway_config
        target: /etc/sap/config.toml
        mode: 0440
    secrets:
      - sap_db_password
    volumes:
      - sap-audio:/data/audio
    deploy:
      replicas: 1
      restart_policy:
        condition: on-failure
        delay: 5s
        max_attempts: 5
        window: 30s
      update_config:
        parallelism: 1
        delay: 10s
        order: start-first
        failure_action: rollback
      placement:
        constraints:
          - node.role == manager
      resources:
        limits:
          memory: 512M
        reservations:
          memory: 128M
    healthcheck: &healthcheck-gateway
      test: ["CMD", "curl", "-f", "http://localhost:8080/health"]
      interval: 15s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      DATABASE_URL: postgres://sap@postgres:5432/sap
      DATABASE_PASSWORD_FILE: /run/secrets/sap_db_password
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  preprocess-worker:
    image: sap-preprocess-worker:latest
    networks:
      - sap-net
    configs:
      - source: sap_preprocess_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-audio:/data/audio
    deploy:
      replicas: 1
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
      resources:
        limits:
          memory: 1G
        reservations:
          memory: 256M
    healthcheck: &healthcheck-preprocess
      test: ["CMD", "curl", "-f", "http://localhost:9101/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  diarize-worker:
    image: sap-diarize-worker:latest
    networks:
      - sap-net
    configs:
      - source: sap_diarize_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-audio:/data/audio
    deploy:
      replicas: 1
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
      resources:
        limits:
          memory: 512M
        reservations:
          memory: 128M
    healthcheck: &healthcheck-diarize
      test: ["CMD", "curl", "-f", "http://localhost:9102/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      DIARIZATION_URL: http://diarization:8003
      RUST_LOG: info

  transcribe-worker:
    image: sap-transcribe-worker:latest
    networks:
      - sap-net
    configs:
      - source: sap_transcribe_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-audio:/data/audio
    deploy:
      replicas: 2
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
      resources:
        limits:
          memory: 512M
        reservations:
          memory: 128M
    healthcheck: &healthcheck-transcribe
      test: ["CMD", "curl", "-f", "http://localhost:9103/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      ASR_PRIMARY_URL: http://asr-primary:8000
      ASR_SECONDARY_URL: http://asr-secondary:8001
      ASR_TERTIARY_URL: http://asr-tertiary:8002
      RUST_LOG: info

  align-merge-worker:
    image: sap-align-merge-worker:latest
    networks:
      - sap-net
    configs:
      - source: sap_align_merge_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-audio:/data/audio
    deploy:
      replicas: 1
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
      resources:
        limits:
          memory: 1G
        reservations:
          memory: 256M
    healthcheck: &healthcheck-align-merge
      test: ["CMD", "curl", "-f", "http://localhost:9104/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  escalate-reconcile-worker:
    image: sap-escalate-reconcile-worker:latest
    networks:
      - sap-net
    configs:
      - source: sap_escalate_reconcile_config
        target: /etc/sap/config.toml
        mode: 0440
    volumes:
      - sap-audio:/data/audio
    deploy:
      replicas: 1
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
      resources:
        limits:
          memory: 1G
        reservations:
          memory: 256M
    healthcheck: &healthcheck-escalate
      test: ["CMD", "curl", "-f", "http://localhost:9105/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  speaker-label-worker:
    image: sap-speaker-label-worker:latest
    networks:
      - sap-net
    configs:
      - source: sap_speaker_label_config
        target: /etc/sap/config.toml
        mode: 0440
    secrets:
      - sap_db_password
    volumes:
      - sap-audio:/data/audio
    deploy:
      replicas: 1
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
      resources:
        limits:
          memory: 512M
        reservations:
          memory: 128M
    healthcheck: &healthcheck-speaker-label
      test: ["CMD", "curl", "-f", "http://localhost:9106/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      DATABASE_URL: postgres://sap@postgres:5432/sap
      DATABASE_PASSWORD_FILE: /run/secrets/sap_db_password
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  finalize-worker:
    image: sap-finalize-worker:latest
    networks:
      - sap-net
    configs:
      - source: sap_finalize_config
        target: /etc/sap/config.toml
        mode: 0440
    secrets:
      - sap_db_password
    volumes:
      - sap-audio:/data/audio
    deploy:
      replicas: 1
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
      resources:
        limits:
          memory: 512M
        reservations:
          memory: 128M
    healthcheck: &healthcheck-finalize
      test: ["CMD", "curl", "-f", "http://localhost:9107/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
    environment:
      DATABASE_URL: postgres://sap@postgres:5432/sap
      DATABASE_PASSWORD_FILE: /run/secrets/sap_db_password
      REDIS_URL: redis://redis:6379
      RUST_LOG: info

  # ─── Admin Dashboard ──────────────────────────────────────────────

  admin:
    image: sap-admin:latest
    networks:
      - sap-net
    ports:
      - target: 3000
        published: 3000
        mode: host
    configs:
      - source: sap_admin_config
        target: /etc/sap/config.toml
        mode: 0440
    secrets:
      - sap_db_password
      - sap_auth_secret
    deploy:
      replicas: 1
      restart_policy:
        condition: on-failure
        delay: 5s
        max_attempts: 3
        window: 30s
      update_config:
        parallelism: 1
        delay: 10s
        order: start-first
        failure_action: rollback
      placement:
        constraints:
          - node.role == manager
      resources:
        limits:
          memory: 512M
        reservations:
          memory: 256M
    healthcheck: &healthcheck-admin
      test: ["CMD", "curl", "-f", "http://localhost:3000/api/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 15s
    environment:
      DATABASE_URL: postgres://sap@postgres:5432/sap
      DATABASE_PASSWORD_FILE: /run/secrets/sap_db_password
      BETTER_AUTH_SECRET_FILE: /run/secrets/sap_auth_secret
      NODE_ENV: production

# ─── Docker Configs ─────────────────────────────────────────────────
# Created at deploy time from docker/config/*.toml files.
# Command: docker config create sap_<name>_config docker/config/<name>.toml

configs:
  sap_gateway_config:
    external: true
  sap_preprocess_config:
    external: true
  sap_diarize_config:
    external: true
  sap_transcribe_config:
    external: true
  sap_align_merge_config:
    external: true
  sap_escalate_reconcile_config:
    external: true
  sap_speaker_label_config:
    external: true
  sap_finalize_config:
    external: true
  sap_asr_primary_config:
    external: true
  sap_asr_secondary_config:
    external: true
  sap_asr_tertiary_config:
    external: true
  sap_diarization_config:
    external: true
  sap_admin_config:
    external: true

# ─── Docker Secrets ─────────────────────────────────────────────────
# Created at deploy time. Never committed to version control.
# Command: docker secret create sap_db_password ./secrets/db_password.txt

secrets:
  sap_db_password:
    external: true
  sap_auth_secret:
    external: true

# ─── Named Volumes ──────────────────────────────────────────────────
# Swarm volumes use local driver by default. For multi-node production,
# switch to NFS or a cluster-aware volume driver (e.g., GlusterFS, Ceph).

volumes:
  sap-postgres-data:
    name: sap-postgres-data
    driver: local
    driver_opts:
      type: none
      o: bind
      device: /var/lib/sap/postgres
  sap-redis-data:
    name: sap-redis-data
    driver: local
    driver_opts:
      type: none
      o: bind
      device: /var/lib/sap/redis
  sap-audio:
    name: sap-audio
    driver: local
    driver_opts:
      type: none
      o: bind
      device: /var/lib/sap/audio
  sap-models:
    name: sap-models
    driver: local
    driver_opts:
      type: none
      o: bind
      device: /var/lib/sap/models

# ─── Networks ───────────────────────────────────────────────────────

networks:
  sap-net:
    name: sap-net
    driver: overlay
    attachable: true
```

**Swarm-specific design decisions:**

1. **Placement constraints**: Postgres, Redis, gateway, and admin are placed on manager nodes. Workers are placed on any worker node. GPU services are placed only on nodes labeled `gpu=true`. This keeps database and API entrypoint co-located with Swarm management while allowing worker scaling across the cluster.

2. **`transcribe-worker` default replicas: 2**: Transcription is the most CPU- and memory-intensive stage (3 ASR calls per segment). Default 2 replicas with ability to scale: `docker service scale sap_transcribe-worker=5`.

3. **`failure_action: rollback` on update_config**: Critical services (gateway, model services, admin) roll back automatically if a new deployment fails healthcheck. Less critical workers (preprocess, diarize, etc.) do not roll back. They just pause deployment.

4. **GPU resources via `generic_resources`**: Swarm uses `generic_resources` (Docker 20.10+ with `--generic-resource "NVIDIA-GPU=1"` on node registration) instead of compose's `deploy.resources.reservations.devices`. Both achieve the same goal: GPU allocation. The compose syntax is simpler for local dev.

5. **Secrets as files**: `POSTGRES_PASSWORD_FILE`, `DATABASE_PASSWORD_FILE`, `BETTER_AUTH_SECRET_FILE` point to files mounted by Docker secrets at `/run/secrets/`. The application reads the secret from the file, not an environment variable. This avoids secrets leaking in `docker inspect` or process listings.

6. **Configs as external objects**: Config files are created separately with `docker config create` before deploy. This keeps the stack file independent of config content. Changing a config means: `docker config create sap_gateway_config_v2 docker/config/gateway.toml`, update the stack file to reference `sap_gateway_config_v2`, then `docker stack deploy`. Docker handles the rolling update.

7. **Volume driver_opts with bind mounts**: For single-node Swarm (the common case), volumes are bind mounts to `/var/lib/sap/`. For multi-node, swap to a network filesystem driver. The stack file documents this with comments.

8. **No `depends_on`**: Swarm schedules services independently. Workers must handle missing dependencies with retry logic (built into Phase 04 crash handling). Application code already has Redis connection retry, model service HTTP retry with exponential backoff.

**Category**: `ultrabrain` | **Skills**: [`programming`, `security-review`]

**Verify**:
```bash
# Validate stack config (no Swarm needed)
docker stack config -c docker/docker-stack.yml

# If Swarm available:
docker swarm init  # if not already
docker node update --label-add gpu=true $(hostname)  # label this node for GPU

# Create configs
for f in docker/config/*.toml; do
  name="sap_$(basename "$f" .toml | tr - _)_config"
  docker config create "$name" "$f"
done

# Create secrets
echo "sap-dev" | docker secret create sap_db_password -
echo "dev-secret-change-in-prod" | docker secret create sap_auth_secret -

# Deploy
docker stack deploy -c docker/docker-stack.yml sap

# Wait for services
docker service ls --filter name=sap_
# All should show REPLICAS 1/1 (or 2/2 for transcribe-worker)

# Check health
for svc in $(docker service ls --filter name=sap_ -q); do
  docker service ps "$svc" --format "{{.Name}}: {{.CurrentState}}"
done

# Verify gateway
curl http://localhost:8080/health

# Tear down
docker stack rm sap
docker config rm $(docker config ls --filter name=sap_ -q)
docker secret rm sap_db_password sap_auth_secret
```

---

### Task 4: Per-service TOML config files with conservative defaults

**WHERE**: `docker/config/{gateway,preprocess,diarize,transcribe,align-merge,escalate-reconcile,speaker-label,finalize,asr-secondary,asr-tertiary,asr-primary,diarization,admin}.toml`

**HOW**:

Each service gets a TOML config file matching what its `main.rs` reads from `/etc/sap/config.toml` (or `SAP_CONFIG_PATH` env var). Values are conservative production defaults from the PRD. Every value is documented with a comment explaining the field and its valid range.

#### gateway.toml

```toml
# SAP Gateway Configuration
# Mounted at /etc/sap/config.toml in the gateway container.
# All values configurable without rebuild. Restart container to apply.

[server]
port = 8080
# Maximum request body size (upload). 500MB covers ~4 hours of WAV at 16kHz mono 16-bit.
max_body_bytes = 524288000

[redis]
url = "redis://redis:6379"
# Connection pool size. Match to expected concurrent job submissions.
pool_size = 10
# Connection timeout in seconds.
connect_timeout_seconds = 5

[postgres]
url = "postgres://sap:sap-dev@postgres:5432/sap"
# Connection pool: max open connections.
max_connections = 20
# Acquire timeout in seconds.
acquire_timeout_seconds = 10

[storage]
# Path to shared audio volume. Gateway writes uploaded files here.
# Workers read from the same mount.
shared_volume_path = "/data/audio"

[job]
# Maximum time to wait for an HTTP response before returning 202 and
# telling the client to poll. 0 = wait indefinitely (default).
max_http_wait_seconds = 0
# Default TTL for uploaded audio files (Redis EXPIRE on job status key).
# After this, the job status is purged. 0 = never expire.
job_status_ttl_seconds = 86400

[logging]
level = "info"
# Log format: "json" or "text"
format = "json"
```

#### preprocess.toml

```toml
# SAP Preprocess Worker Configuration

[redis]
url = "redis://redis:6379"
pool_size = 5
connect_timeout_seconds = 5
# Queue name to consume from (must match gateway's publish queue)
consume_queue = "sap:stage:preprocess"
# Queue name to publish to (next stage)
publish_queue = "sap:stage:diarize"

[audio]
# Minimum signal-to-noise ratio in dB. Segments below this are flagged
# as low quality and may be escalated to the operator queue.
snr_threshold_db = 10.0
# Target sample rate for pipeline processing.
target_sample_rate_hz = 16000
# Maximum segment duration in seconds. Longer segments are split.
max_segment_duration_seconds = 30.0
# Minimum segment duration in seconds. Shorter segments are discarded
# or merged with neighbors.
min_segment_duration_seconds = 0.5

[vad]
# Voice activity detection aggressiveness. 0 = least aggressive (keeps more audio),
# 3 = most aggressive (removes more silence). Default 2 is balanced.
aggressiveness = 2
# Minimum silence duration to trigger a segment boundary, in seconds.
min_silence_duration_ms = 500
# Padding added to each side of a detected speech segment, in seconds.
speech_pad_ms = 200

[logging]
level = "info"
format = "json"
```

#### diarize.toml

```toml
# SAP Diarize Worker Configuration

[redis]
url = "redis://redis:6379"
pool_size = 5
connect_timeout_seconds = 5
consume_queue = "sap:stage:diarize"
publish_queue = "sap:stage:transcribe"

[diarization]
# URL of the diarization model service (sherpa-onnx or pyannote).
service_url = "http://diarization:8003"
# HTTP request timeout for diarization calls.
request_timeout_seconds = 120

[audio]
# Path to shared audio volume.
shared_volume_path = "/data/audio"

[logging]
level = "info"
format = "json"
```

#### transcribe.toml

```toml
# SAP Transcribe Worker Configuration

[redis]
url = "redis://redis:6379"
pool_size = 10
connect_timeout_seconds = 5
consume_queue = "sap:stage:transcribe"
publish_queue = "sap:stage:align-merge"

[asr]
# Primary ASR service (Qwen3-ASR via vLLM, GPU-accelerated).
primary_url = "http://asr-primary:8000"
# Secondary ASR (Whisper large-v3 via sherpa-onnx).
secondary_url = "http://asr-secondary:8001"
# Tertiary ASR (Parakeet-TDT via sherpa-onnx).
tertiary_url = "http://asr-tertiary:8002"
# Per-request timeout for each ASR call.
request_timeout_seconds = 90
# Language hint sent to ASR services. "" = auto-detect.
default_language = ""

[escalation]
# Confidence threshold below which a segment is escalated to
# operator review. 0.0 = escalate everything, 1.0 = never escalate.
escalation_threshold = 0.8
# QA flagging threshold. Segments below this confidence are flagged
# for human QA review but still included in output.
qa_flag_threshold = 0.7

[audio]
shared_volume_path = "/data/audio"

[logging]
level = "info"
format = "json"
```

#### align-merge.toml

```toml
# SAP Align-Merge Worker Configuration

[redis]
url = "redis://redis:6379"
pool_size = 5
connect_timeout_seconds = 5
consume_queue = "sap:stage:align-merge"
publish_queue = "sap:stage:escalate-reconcile"

[alignment]
# Maximum gap in seconds between adjacent segments that will be
# merged into a single segment. Larger gaps = fewer, longer segments.
merge_gap_seconds = 1.0
# Maximum allowed drift between ASR timestamps and diarization
# timestamps. If a segment's timing drifts more than this, it is
# flagged for reconciliation.
max_timestamp_drift_seconds = 2.0

[audio]
shared_volume_path = "/data/audio"

[logging]
level = "info"
format = "json"
```

#### escalate-reconcile.toml

```toml
# SAP Escalate-Reconcile Worker Configuration

[redis]
url = "redis://redis:6379"
pool_size = 5
connect_timeout_seconds = 5
consume_queue = "sap:stage:escalate-reconcile"
publish_queue = "sap:stage:speaker-label"

[escalation]
# Segments with confidence below this threshold are routed to the
# operator escalation queue. Must match transcribe worker's threshold
# for consistency.
escalation_threshold = 0.8
# Maximum number of reconciliation attempts before giving up and
# flagging the segment as unreconciled.
max_reconciliation_attempts = 2
# Strategy for reconciling conflicting ASR outputs:
# "majority" = pick the transcript most ASR engines agree on
# "highest_confidence" = pick the transcript with highest confidence
# "primary_only" = always trust primary ASR
reconciliation_strategy = "highest_confidence"

[operator_queue]
# Whether to enable the operator review queue. When disabled,
# low-confidence segments are still flagged but not routed to a
# separate queue. In airgapped deployments, this is typically false.
enabled = false
# Webhook URL to notify operators of new escalated segments.
# Only used when enabled = true.
webhook_url = ""

[audio]
shared_volume_path = "/data/audio"

[logging]
level = "info"
format = "json"
```

#### speaker-label.toml

```toml
# SAP Speaker Label Worker Configuration

[redis]
url = "redis://redis:6379"
pool_size = 5
connect_timeout_seconds = 5
consume_queue = "sap:stage:speaker-label"
publish_queue = "sap:stage:finalize"

[postgres]
url = "postgres://sap:sap-dev@postgres:5432/sap"
max_connections = 10
acquire_timeout_seconds = 10

[speaker]
# Minimum cosine similarity between a segment embedding and an
# enrolled speaker embedding to consider it a match.
# 1.0 = perfect match required (never happens in practice).
# 0.95 = conservative (fewer false positives, more unknowns).
# 0.90 = permissive (labels more segments, risk of mislabeling).
enrollment_confidence_floor = 0.95
# Maximum number of enrollment samples stored per speaker.
# Older samples beyond this cap are pruned.
enrollment_sample_cap = 20

[audio]
shared_volume_path = "/data/audio"

[logging]
level = "info"
format = "json"
```

#### finalize.toml

```toml
# SAP Finalize Worker Configuration

[redis]
url = "redis://redis:6379"
pool_size = 5
connect_timeout_seconds = 5
consume_queue = "sap:stage:finalize"
# No publish_queue — this is the terminal stage.

[postgres]
url = "postgres://sap:sap-dev@postgres:5432/sap"
max_connections = 10
acquire_timeout_seconds = 10

[output]
# Output format for the completed job result:
# "sap_json" = full structured JSON with segments, speakers, confidences
# "srt" = SubRip subtitle format
# "vtt" = WebVTT format
# "plain" = plain text transcript
default_format = "sap_json"

[webhook]
# Whether to call the client's webhook URL on job completion.
enabled = true
# HTTP request timeout for webhook delivery.
timeout_seconds = 30
# Number of retry attempts on webhook delivery failure.
max_retries = 3
# Backoff multiplier between retries (exponential).
retry_backoff_base_seconds = 2

[audio]
shared_volume_path = "/data/audio"

[logging]
level = "info"
format = "json"
```

#### asr-secondary.toml, asr-tertiary.toml, asr-primary.toml, diarization.toml

These are model service configs. They are minimal since model services are thin HTTP wrappers. Primary config controls vLLM; secondary/tertiary control sherpa-onnx; diarization controls the diarization pipeline.

```toml
# SAP ASR Secondary Configuration (Whisper large-v3 via sherpa-onnx)

[server]
port = 8001

[model]
# Path to Whisper ONNX model files.
model_path = "/models/whisper-large-v3"
# Number of threads for ONNX Runtime inference.
num_threads = 4
# Whether to use CUDA execution provider (requires GPU).
use_gpu = false

[logging]
level = "info"
format = "json"
```

```toml
# SAP ASR Tertiary Configuration (Parakeet-TDT via sherpa-onnx)

[server]
port = 8002

[model]
model_path = "/models/parakeet-tdt"
num_threads = 4
use_gpu = false

[logging]
level = "info"
format = "json"
```

```toml
# SAP ASR Primary Configuration (Qwen3-ASR via vLLM)

[server]
port = 8000

[model]
# Path to Qwen3-ASR model weights.
model_path = "/models/qwen3-asr-1.7b"
# vLLM tensor parallel size. 1 = single GPU. Increase for multi-GPU.
tensor_parallel_size = 1
# Maximum model sequence length (tokens).
max_model_len = 8192
# GPU memory utilization fraction. 0.90 = leave 10% for KV cache overhead.
gpu_memory_utilization = 0.90

[logging]
level = "info"
format = "json"
```

```toml
# SAP Diarization Service Configuration (sherpa-onnx speaker diarization)

[server]
port = 8003

[model]
# Path to pyannote segmentation model.
segmentation_model_path = "/models/pyannote-segmentation"
# Path to 3D-Speaker embedding model.
embedding_model_path = "/models/3dspeaker-embedding"
num_threads = 4
use_gpu = false

[clustering]
# Minimum number of speakers to assume. Prevents under-clustering.
min_speakers = 1
# Maximum number of speakers to assume. Prevents over-clustering.
max_speakers = 10

[logging]
level = "info"
format = "json"
```

#### admin.toml

```toml
# SAP Admin Dashboard Configuration

[server]
port = 3000

[database]
url = "postgres://sap:sap-dev@postgres:5432/sap"
max_connections = 10

[auth]
# better-auth secret for session encryption.
# In production, set via BETTER_AUTH_SECRET_FILE (Docker secret).
secret = "dev-secret-change-in-prod"
# Session duration before re-authentication required.
session_max_age_seconds = 86400

[analytics]
# Cache TTL for analytics queries (dashboard is read-heavy).
cache_ttl_seconds = 300

[rag]
# RAG external API settings (Phase 07 — operator assist).
[rag.external_api]
# Default cache TTL for RAG API responses.
default_cache_ttl_seconds = 7200

[logging]
level = "info"
format = "json"
```

**Category**: `quick` | **Skills**: [`programming`]

**Verify**:
```bash
# Validate all TOML files parse correctly
for f in docker/config/*.toml; do
  python3 -c "import tomllib; tomllib.load(open('$f', 'rb')); print(f'OK: $f')"
done

# Verify mount works: change escalation_threshold in docker/config/transcribe.toml
# from 0.8 to 0.75. Restart transcribe-worker. Check logs or behavior.
sed -i 's/escalation_threshold = 0.8/escalation_threshold = 0.75/' docker/config/transcribe.toml
docker compose -f docker/docker-compose.yml restart transcribe-worker
docker compose -f docker/docker-compose.yml logs transcribe-worker | grep "escalation"
# Restore default
sed -i 's/escalation_threshold = 0.75/escalation_threshold = 0.8/' docker/config/transcribe.toml
```

---

### Task 5: Airgapped build documentation

**WHERE**: `docs/airgapped-build.md`

**HOW**:

Write a complete operational guide for deploying SAP in environments with no internet access. This is the document an operator follows step by step. It covers the entire lifecycle: build prep on an internet-connected machine, transfer to the airgapped host, deployment, and verification.

The document should be written in clear, imperative prose. Every command is copy-paste ready. Every section explains *why* the step exists, not just what to run.

#### Document Structure

1. **Overview**: What airgapped means for SAP. Which components need internet at build time (model download, Docker base image pull, crate dependency resolution). Which components run without internet at runtime (everything, by design).

2. **Prerequisites**: Internet-connected build machine requirements (Docker 24+, 50GB+ free disk, git). Airgapped host requirements (Docker 24+, Docker Swarm initialized, GPU drivers + nvidia-container-toolkit if using GPU, NFS mount for shared volumes if multi-node). Network topology: no egress allowed from airgapped host.

3. **Build Preparation (Internet-Connected Machine)**:
   - Clone the repository at the release tag.
   - Run `scripts/fetch-models.sh` to download all model weights. Verify checksums.
   - Build all Docker images with `docker build`. Tag with release version.
   - Export images to a single tar archive: `docker save`.
   - Verify the tar archive contains all images: `docker save` output size, `docker load --dry-run`.
   - Package configs, secrets, and stack file alongside the image archive.

4. **Transfer to Airgapped Host**:
   - Physical transfer options: USB drive, cross-domain data diode, one-way SFTP drop.
   - File integrity: SHA256 checksums verified after transfer.
   - Directory structure on the airgapped host.

5. **Airgapped Deployment**:
   - Load images: `docker load -i sap-images.tar`.
   - Create Swarm secrets from transferred secret files.
   - Create Docker configs from transferred TOML files.
   - Deploy the stack: `docker stack deploy -c docker-stack.yml sap`.
   - Wait for all services to become healthy.

6. **Verification**:
   - Healthcheck audit: every service reports healthy.
   - Functional test: submit a known audio file, verify response.
   - Confirm zero outbound network calls during test (monitor with `iptables` or host firewall logs).

7. **Model Licensing Compliance**:
   - Full list of models and their licenses (Apache 2.0, CC-BY-4.0, MIT, etc.).
   - Where to find license files in the model directories.
   - Compliance obligations: attribution in documentation, no sublicensing restrictions violated.
   - Note: all models used are open-weight and permitted for commercial use.

8. **Troubleshooting**:
   - Common failure modes: missing GPU labels on Swarm nodes, volume mount paths not created on host, config files not created before deploy, secret files not readable.
   - Diagnostic commands: `docker service ps`, `docker service logs`, `docker node inspect`.
   - Recovery: how to roll back a bad deploy, how to re-deploy with updated configs.

**Category**: `writing` | **Skills**: [`programming`]

**Verify**:
```bash
# Walk through the document on a test airgapped VM:
# 1. Follow build prep steps on internet-connected machine
# 2. Transfer artifacts
# 3. Follow deploy steps on airgapped machine
# 4. Verify all services healthy
# 5. Run a test job
# 6. Check firewall logs for outbound attempts — must be zero

# Quick sanity: document is syntactically valid markdown
# and all command examples parse correctly.
```

---

### Task 6: Healthcheck endpoints on every service — no external network dependency

**WHERE**: Every `services/*/src/main.rs` (Rust) or `services/*/serve.py` (Python), every `services/*/Dockerfile`

**HOW**:

Every service must expose a `GET /health` endpoint that:
- Returns HTTP 200 when the service is ready to accept work.
- Returns JSON: `{ "status": "ok", "version": "..." }` (Rust) or `{ "status": "ok", "model_loaded": true }` (model services).
- Does NOT call any external service. Does not ping Redis, Postgres, or model services. The healthcheck tests only that the HTTP server is running. Deeper dependency health is checked separately by orchestration (depends_on in compose, restart policies in Swarm).
- Does NOT perform heavy computation. Responds in under 10ms. Model loading status is cached (set once on startup).

#### Rust Service Healthcheck Pattern

In `main.rs`, add an axum route:

```rust
use axum::{routing::get, Json, Router};
use serde::Serialize;

#[derive(Serialize)]
struct HealthResponse {
    status: String,
    version: String,
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

// In the router setup:
let app = Router::new()
    .route("/health", get(health))
    // ... other routes
```

#### Python Service Healthcheck Pattern (asr-primary)

In `serve.py`:

```python
from fastapi import FastAPI

app = FastAPI()
model_loaded = False

@app.on_event("startup")
async def load_model():
    global model_loaded
    # ... load Qwen3-ASR model ...
    model_loaded = True

@app.get("/health")
async def health():
    return {
        "status": "ok",
        "model_loaded": model_loaded,
    }
```

#### Admin Dashboard Healthcheck

Already implemented in Phase 09 as `GET /api/health`. It checks DB connectivity since the dashboard depends on Postgres. This is an exception to the "no external dependency" rule because the admin dashboard's sole purpose is DB interaction. The DB check is lightweight: `SELECT 1`.

#### Docker HEALTHCHECK Instructions

Every Dockerfile must include a HEALTHCHECK. The pattern varies by service type:

| Service Type | HEALTHCHECK | Interval | Start Period |
|---|---|---|---|
| Rust workers (fast startup) | `curl -f http://localhost:{port}/health \|\| exit 1` | 30s | 10s |
| Gateway | same | 15s | 10s |
| Model services (model loading) | same | 30s | 30-60s |
| Admin dashboard | `curl -f http://localhost:3000/api/health \|\| exit 1` | 30s | 15s |

Start periods account for model loading time. Qwen3-ASR 1.7B takes 30-60 seconds to load into vLLM. sherpa-onnx models load in 10-20 seconds.

#### Verification Commands

```bash
# Check healthcheck config in image
docker inspect sap-gateway:latest | jq '.[0].Config.Healthcheck'

# After starting containers, check health status
docker inspect sap-gateway | jq '.[0].State.Health.Status'
# Should return "healthy"

# Direct healthcheck endpoint test
curl -s http://localhost:8080/health | jq .
# {"status":"ok","version":"0.1.0"}

curl -s http://localhost:8000/health | jq .
# {"status":"ok","model_loaded":true}

# All services healthy in compose
docker compose -f docker/docker-compose.yml ps
# STATUS column should show "healthy" for all services
```

**Category**: `quick` | **Skills**: [`programming`]

**Verify**:
```bash
# After full stack up, check every service
for port in 8080 9101 9102 9103 9104 9105 9106 9107 8000 8001 8002 8003 3000; do
  status=$(curl -s -o /dev/null -w "%{http_code}" "http://localhost:$port/health" 2>/dev/null || echo "fail")
  echo "port $port: $status"
done
# All should return 200

# Verify no external network calls in healthcheck
# (inspect Docker HEALTHCHECK instruction, confirm localhost URL)
docker inspect sap-gateway | jq '.[0].Config.Healthcheck.Test'
# Should contain "http://localhost:8080/health"

# Docker health status
docker compose -f docker/docker-compose.yml ps --format "table {{.Name}}\t{{.Status}}"
```

---

### Task 7: Stack deployment smoke test

**WHERE**: `tests/smoke/deploy.sh`

**HOW**:

Write a Bash script that serves as the definitive smoke test for a deployed stack. It verifies every service is healthy, the pipeline processes a real audio file end to end, and the admin dashboard is reachable.

The smoke test is designed for:
- **CI**: runs against a freshly deployed compose stack, fails fast on regressions.
- **Operator validation**: operator runs this after airgapped deploy to confirm everything works.
- **Local dev**: developer runs this after `docker compose up` to verify their changes.

#### Smoke Test Script

```bash
#!/usr/bin/env bash
# SAP Stack Deployment Smoke Test
#
# Usage:
#   bash tests/smoke/deploy.sh                    # default: docker compose
#   bash tests/smoke/deploy.sh --swarm            # against Swarm stack
#   bash tests/smoke/deploy.sh --host 10.0.0.5    # remote host
#
# Prerequisites:
#   Stack deployed and all services healthy.
#   curl, jq, ffprobe installed on test machine.
#   Test audio file at tests/fixtures/sample-en.wav

set -euo pipefail

# ─── Configuration ──────────────────────────────────────────────────

GATEWAY_URL="${SAP_GATEWAY_URL:-http://localhost:8080}"
ADMIN_URL="${SAP_ADMIN_URL:-http://localhost:3000}"
TEST_AUDIO="${SAP_TEST_AUDIO:-tests/fixtures/sample-en.wav}"
TIMEOUT_JOB=120  # seconds to wait for job completion
POLL_INTERVAL=5  # seconds between status polls

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

pass_count=0
fail_count=0

pass() { echo -e "${GREEN}[PASS]${NC} $1"; pass_count=$((pass_count + 1)); }
fail() { echo -e "${RED}[FAIL]${NC} $1"; fail_count=$((fail_count + 1)); }

# ─── Phase 1: Healthcheck Audit ─────────────────────────────────────

echo ""
echo "=== Phase 1: Healthcheck Audit ==="
echo ""

HEALTH_ENDPOINTS=(
  "8080:/health:gateway"
  "9101:/health:preprocess-worker"
  "9102:/health:diarize-worker"
  "9103:/health:transcribe-worker"
  "9104:/health:align-merge-worker"
  "9105:/health:escalate-reconcile-worker"
  "9106:/health:speaker-label-worker"
  "9107:/health:finalize-worker"
  "8000:/health:asr-primary"
  "8001:/health:asr-secondary"
  "8002:/health:asr-tertiary"
  "8003:/health:diarization"
)

for entry in "${HEALTH_ENDPOINTS[@]}"; do
  IFS=':' read -r port path name <<< "$entry"
  url="http://localhost:${port}${path}"
  http_code=$(curl -s -o /dev/null -w "%{http_code}" "$url" --max-time 5 2>/dev/null || echo "000")
  if [ "$http_code" = "200" ]; then
    pass "$name ($url) → 200"
  else
    fail "$name ($url) → $http_code (expected 200)"
  fi
done

# Admin healthcheck
admin_health=$(curl -s "$ADMIN_URL/api/health" --max-time 5 2>/dev/null || echo '{"status":"error"}')
if echo "$admin_health" | jq -e '.status == "ok"' > /dev/null 2>&1; then
  pass "admin dashboard ($ADMIN_URL/api/health) → ok"
else
  fail "admin dashboard ($ADMIN_URL/api/health) → $(echo "$admin_health" | head -c 100)"
fi

# ─── Phase 2: End-to-End Pipeline Test ──────────────────────────────

echo ""
echo "=== Phase 2: End-to-End Pipeline Test ==="
echo ""

if [ ! -f "$TEST_AUDIO" ]; then
  fail "test audio file not found: $TEST_AUDIO"
else
  pass "test audio file exists: $TEST_AUDIO"
fi

echo "Submitting job to $GATEWAY_URL/jobs ..."

# Submit job
submit_response=$(curl -s -X POST "$GATEWAY_URL/jobs" \
  -F "audio=@$TEST_AUDIO" \
  -F "webhook_url=http://localhost:9999/callback" \
  --max-time 30 2>/dev/null)

job_id=$(echo "$submit_response" | jq -r '.jobId // empty')
if [ -n "$job_id" ]; then
  pass "job submitted: jobId=$job_id"
else
  fail "job submission failed: $(echo "$submit_response" | head -c 200)"
  echo ""
  echo "=== Results ==="
  echo "Passed: $pass_count"
  echo "Failed: $fail_count"
  exit 1
fi

# Poll for completion
echo "Polling for job completion (timeout: ${TIMEOUT_JOB}s) ..."
elapsed=0
job_status="pending"
while [ "$elapsed" -lt "$TIMEOUT_JOB" ]; do
  status_response=$(curl -s "$GATEWAY_URL/jobs/$job_id" --max-time 5 2>/dev/null || echo '{}')
  job_status=$(echo "$status_response" | jq -r '.status // "unknown"')
  
  case "$job_status" in
    completed)
      pass "job completed in ${elapsed}s"
      break
      ;;
    failed)
      fail "job failed: $(echo "$status_response" | jq -r '.errorMessage // "unknown error"')"
      break
      ;;
    *)
      sleep "$POLL_INTERVAL"
      elapsed=$((elapsed + POLL_INTERVAL))
      ;;
  esac
done

if [ "$job_status" != "completed" ]; then
  fail "job did not complete within ${TIMEOUT_JOB}s (status: $job_status)"
fi

# ─── Phase 3: Result Validation ─────────────────────────────────────

echo ""
echo "=== Phase 3: Result Validation ==="
echo ""

# Fetch result
result_response=$(curl -s "$GATEWAY_URL/jobs/$job_id/result" --max-time 10 2>/dev/null || echo '{}')

# Check result structure
if echo "$result_response" | jq -e '.segments | type == "array"' > /dev/null 2>&1; then
  segment_count=$(echo "$result_response" | jq '.segments | length')
  pass "result has $segment_count segments"
else
  fail "result missing segments array"
fi

if echo "$result_response" | jq -e '.text | type == "string"' > /dev/null 2>&1; then
  text_length=$(echo "$result_response" | jq -r '.text' | wc -c)
  pass "result has text ($text_length chars)"
else
  fail "result missing text field"
fi

# ─── Phase 4: Admin Dashboard Reachability ──────────────────────────

echo ""
echo "=== Phase 4: Admin Dashboard ==="
echo ""

# Check jobs list endpoint
jobs_list=$(curl -s "$ADMIN_URL/api/trpc/jobs.list" --max-time 5 2>/dev/null || echo '{}')
if echo "$jobs_list" | jq -e '.result.data' > /dev/null 2>&1; then
  pass "admin jobs.list returns data"
else
  fail "admin jobs.list unreachable or empty"
fi

# ─── Phase 5: Config Mount Verification ─────────────────────────────

echo ""
echo "=== Phase 5: Config Mount Verification ==="
echo ""

# Check that the transcribe-worker is using the mounted config
# (indirect verification: the escalation_threshold in the config
# should be reflected in behavior, but for smoke we just check
# the config is mounted and readable)
transcribe_config=$(docker compose -f docker/docker-compose.yml exec -T transcribe-worker \
  cat /etc/sap/config.toml 2>/dev/null || echo "")
if [ -n "$transcribe_config" ]; then
  pass "transcribe-worker config mounted and readable"
else
  fail "transcribe-worker config not readable"
fi

# ─── Summary ────────────────────────────────────────────────────────

echo ""
echo "========================================"
echo "  Smoke Test Results"
echo "========================================"
echo -e "  ${GREEN}Passed: $pass_count${NC}"
echo -e "  ${RED}Failed: $fail_count${NC}"
echo "========================================"
echo ""

if [ "$fail_count" -gt 0 ]; then
  exit 1
fi
```

**Category**: `deep` | **Skills**: [`programming`, `debugging`]

**Verify**:
```bash
# Run against compose stack
docker compose -f docker/docker-compose.yml up -d
sleep 30  # let services stabilize
bash tests/smoke/deploy.sh

# Expected output: all phases pass, exit code 0

# Run against Swarm (if available)
docker stack deploy -c docker/docker-stack.yml sap
sleep 60
bash tests/smoke/deploy.sh --swarm

# CI integration: add to turbo.json or Makefile
# test:smoke: bash tests/smoke/deploy.sh
```

---

## Acceptance Criteria

- [ ] `docker compose up` starts all 15+ services and admin dashboard
- [ ] `docker stack deploy` to Swarm succeeds (if Swarm available) or `docker stack config` validates
- [ ] All services have `/health` endpoints responding 200
- [ ] All Dockerfiles use multi-stage builds (builder + slim runtime)
- [ ] GPU services declare GPU requirements correctly (nvidia-container-runtime, generic_resources)
- [ ] Shared volume `sap-audio` mounted identically on all workers and gateway
- [ ] Config files mounted (not baked); changing a config does not require rebuild
- [ ] Airgapped build doc complete and verified (no runtime external calls)
- [ ] docker-compose.yml and docker-stack.yml structurally consistent
- [ ] Service restart policies: on-failure with backoff
- [ ] Healthchecks: no external network dependency

---

## Commit Strategy

Branch: `phase-10-container`

Atomic commits:

1. `feat(docker): add per-service multi-stage Dockerfiles for all Rust workers`
   - 8 Dockerfiles: gateway + 7 stage workers
   - Each uses cargo-chef for dependency caching
   - Runtime: debian:bookworm-slim with ca-certificates, libssl3, libasound2, curl

2. `feat(docker): add docker-compose.yml with full stack (15+ services)`
   - Extends Phase 01 stub with all application services
   - GPU services gated behind `profiles: [gpu]`
   - Shared volumes: sap-audio, sap-models, sap-postgres-data, sap-redis-data
   - workers depend on infra with `condition: service_healthy`

3. `feat(docker): add docker-stack.yml for Swarm deployment with GPU resources`
   - Placement constraints for manager/worker/GPU nodes
   - External configs and secrets
   - Rolling update config with failure_action: rollback on critical services
   - Overlay network with attachable: true

4. `feat(config): add per-service mounted TOML config files with conservative defaults`
   - 13 config files under docker/config/
   - Documented conservative defaults matching PRD thresholds
   - Bind-mounted in compose, Docker configs in stack

5. `docs: add airgapped build process documentation`
   - Complete operational guide at docs/airgapped-build.md
   - Model licensing compliance appendix
   - Troubleshooting section

6. `feat(health): add /health endpoints and Docker HEALTHCHECK to all services`
   - Rust services: axum route returning `{ status, version }`
   - Python asr-primary: FastAPI route returning `{ status, model_loaded }`
   - Admin: existing `/api/health` with DB check
   - All healthchecks use localhost, no external calls

7. `test(smoke): add stack deployment smoke test`
   - Smoke test script covering healthchecks, e2e pipeline, admin, config
   - Works against compose and swarm
   - CI-integrable (exit code 0 on success)


---

## Live System Containerization (PRD: live transcripts §8)

### Task 8: Live service Dockerfiles
- **WHERE**: `services/{live-gateway,fallback-ingest,live-correction-worker,asr-live-fallback,asr-live-fast-en}/Dockerfile`
- **HOW**:
  - Same multi-stage pattern as Phase 10 Task 1 (Rust workers): builder (cargo chef) → runtime (debian:bookworm-slim)
  - `live-gateway`: No GPU. Exposes HTTP port (for POST /v1/live-sessions, submit-for-processing) + WebSocket port. Mount shared volume `/data/audio` for dual-tee recording.
  - `fallback-ingest`: No GPU. Exposes HTTP port. Mount same shared volume. Simpler than live-gateway (no session state machine, no turn detection).
  - `live-correction-worker`: No GPU. Consumes from Redis pub/sub. Calls asr-primary. Mount shared volume (reads recorded audio).
  - `asr-live-fallback`, `asr-live-fast-en`: GPU (nvidia/cuda base). Mount models RO. Expose WebSocket port.
  - Healthchecks: `curl localhost:{port}/health` for HTTP; custom wscat or curl-based WS health check for WebSocket services
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `docker build` each live service

### Task 9: Add live services to docker-compose.yml and docker-stack.yml
- **WHERE**: `docker/docker-compose.yml`, `docker/docker-stack.yml`
- **HOW**:
  - **Compose additions**:
    ```yaml
    live-gateway:
      build: ../services/live-gateway
      ports: ["8081:8080", "8082:8081"]  # HTTP + WS
      volumes: [sap_audio:/data/audio, ./config:/etc/sap:ro]
      depends_on: [redis, postgres]
    
    fallback-ingest:
      build: ../services/fallback-ingest
      ports: ["8083:8080"]
      volumes: [sap_audio:/data/audio]
      depends_on: [redis]
    
    live-correction-worker:
      build: ../services/live-correction-worker
      volumes: [sap_audio:/data/audio, ./config:/etc/sap:ro]
      depends_on: [redis, asr-primary]
    
    asr-live-fallback:
      build: ../services/asr-live-fallback
      volumes: [./models:/models:ro]
      deploy: { resources: { reservations: { devices: [{ driver: nvidia, count: 1, capabilities: [gpu] }] } } }
    
    asr-live-fast-en:
      build: ../services/asr-live-fast-en
      volumes: [./models:/models:ro]
      deploy: { resources: { reservations: { devices: [{ driver: nvidia, count: 1, capabilities: [gpu] }] } } }
    ```
  - **Stack additions**: Same services with Swarm `deploy` configs (replicas, placement constraints, generic_resources for GPU). Config files mounted via Docker configs.
  - Fast-tier language services are deployment-specific: `docker-stack.yml` defines whatever languages the admin configured; compose uses a sensible default set.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `docker compose -f docker/docker-compose.yml config` validates; `docker stack config -c docker/docker-stack.yml` validates

### Updated Acceptance Criteria
- [ ] All live services build with `docker build`
- [ ] `docker compose up` starts live-gateway, fallback-ingest, correction-worker, and live model services
- [ ] `docker-stack.yml` includes all live services with GPU resources where applicable
- [ ] Live services share the sap_audio volume with async pipeline workers
- [ ] Live services have healthchecks (no external network dependency)

### Updated Commit Strategy (additions)
8. `feat(docker): add Dockerfiles for all live services`
9. `feat(docker): add live services to compose and stack files`
