# Deployment

Two supported deployment modes: **Docker Compose** (local dev, single host) and **Docker
Swarm** (production, multi-node). Both bring up the full stack: Redis, Postgres, model
services, pipeline workers, gateway, and admin dashboard.

The two files describe slightly different service sets today. Compose defines **22
services**; Swarm defines **21 services** and is missing `live-gateway`. Three more services
are implemented but not yet wired into either file. Details below.

## Prerequisites

- Docker 24+ with Compose v2 (dev), or a Docker Swarm cluster (prod).
- For GPU services (`asr-primary`, `tts-primary`): an NVIDIA GPU plus drivers on the target
  node.
- Model weights present under `docker/models/` (see `scripts/fetch-models.sh` and
  [docs/airgapped-build.md](airgapped-build.md)).
- For multi-node Swarm: shared storage for `/tmp/sap-audio` (NFS or equivalent) mounted
  identically on every worker node.

## Service inventory

| Service | Compose | Swarm | Published host port | Container port |
|---|---|---|---|---|
| redis | yes | yes | 6379 | 6379 |
| postgres | yes | yes | 5432 | 5432 |
| gateway | yes | yes | 3000 | 3000 |
| admin | yes | yes | 3001 | 3000 |
| asr-primary | yes | yes | 8000 | 8000 |
| asr-secondary | yes | yes | 8001 | 8080 |
| asr-tertiary | yes | yes | 8002 | 8080 |
| diarization | yes | yes | 8003 | 8080 |
| asr-live-fallback | yes | yes | 8004 | 8080 |
| asr-live-fast-en | yes | yes | 8005 | 8080 |
| tts-primary | yes | yes | 8010 | 8000 |
| tts-fallback | yes | yes | 8011 | 8000 |
| tts-gateway | yes | yes | 3120 | 3120 |
| live-gateway | yes | **no** | 8090 | 8090 |
| voice-agent-gateway | no | no | 8091 (not wired) | 8091 |
| fallback-ingest | no | no | 3200 (not wired) | 3200 |
| preprocess-worker | yes | yes | (none) | health 9101 |
| diarize-worker | yes | yes | (none) | health 9102 |
| transcribe-worker | yes | yes | (none) | health 9103 |
| align-merge-worker | yes | yes | (none) | health 9104 |
| escalate-reconcile-worker | yes | yes | (none) | health 9105 |
| speaker-label-worker | yes | yes | (none) | health 9106 |
| finalize-worker | yes | yes | (none) | health 9107 |
| dlq-worker | yes | yes | 8090 | 8090 |

Worker health ports 9101-9107 are internal only. Probe them via
`docker compose exec <svc> curl localhost:<port>/health`, or `docker service` health checks
in Swarm.

## Port matrix

| Host port | Service | Notes |
|---|---|---|
| 3000 | gateway | async transcription HTTP API |
| 3001 | admin | maps to container 3000 |
| 5432 | postgres | pgvector |
| 6379 | redis | streams + state |
| 8000 | asr-primary | Qwen3-ASR (vLLM), GPU |
| 8001 | asr-secondary | Whisper, maps to container 8080 |
| 8002 | asr-tertiary | Parakeet-TDT, maps to container 8080 |
| 8003 | diarization | pyannote + 3D-Speaker, maps to container 8080 |
| 8004 | asr-live-fallback | FunASR multilingual, maps to container 8080 |
| 8005 | asr-live-fast-en | Zipformer English, maps to container 8080 |
| 8010 | tts-primary | Qwen3-TTS, maps to container 8000, GPU |
| 8011 | tts-fallback | Chatterbox, maps to container 8000 |
| 3120 | tts-gateway | TTS streaming API |
| 8090 | live-gateway | live WebSocket gateway. Config default port is 3100; Compose sets `PORT=8090`. |
| 8090 | dlq-worker | health/HTTP port (`DLQ_PORT`, default 8090). |
| 8091 | voice-agent-gateway | default port; **not in Compose or Swarm** |
| 3200 | fallback-ingest | default port; **not in Compose or Swarm** |
| 9101-9107 | workers | internal `/health` ports |

### Port collision in Compose

`dlq-worker` and `live-gateway` both map host port **8090** in `docker/docker-compose.yml`.
On a single host this means one of the two fails to bind (Compose does not detect the
conflict at parse time). This is a real bug, not a documentation artifact. To run both,
remap one of them, for example give `live-gateway` `3100:8090` or `dlq-worker`
`8090:8090` under a different host port. Do not assume both are reachable on 8090
simultaneously.

## Docker Compose (dev)

```bash
cd docker
docker compose up -d --build
```

Compose services (22): `redis`, `postgres`, `admin`, `asr-primary`, `asr-secondary`,
`asr-tertiary`, `diarization`, `tts-primary`, `tts-fallback`, `tts-gateway`,
`asr-live-fallback`, `asr-live-fast-en`, `live-gateway`, `gateway`, `preprocess-worker`,
`diarize-worker`, `transcribe-worker`, `align-merge-worker`, `escalate-reconcile-worker`,
`speaker-label-worker`, `finalize-worker`, `dlq-worker`.

GPU scheduling in Compose uses the `deploy.resources.reservations.devices` block with the
`nvidia` driver on `asr-primary` and `tts-primary`.

Run the smoke test after bring-up:

```bash
bash tests/smoke/deploy.sh            # compose mode
```

## Docker Swarm (prod)

```bash
# one-time node setup
docker swarm init
docker node update --label-add gpu=true <gpu-node>
docker node update --label-add role=manager <manager-node>
mkdir -p /var/lib/sap/{postgres,redis,models} /tmp/sap-audio

# secrets and configs (before first deploy)
docker secret create better_auth_secret <file>
docker config create sap_voices docker/config/voices.toml

# build images (one per service; see airgapped-build.md)
docker build -t sap-gateway:latest services/gateway
docker build -t sap-preprocess-worker:latest services/preprocess-worker
# ... etc.

docker stack deploy -c docker/docker-stack.yml sap
```

```bash
docker stack rm sap   # teardown
```

Swarm services (21): the full Compose set **minus `live-gateway`**. `voice-agent-gateway`,
`live-correction-worker`, and `fallback-ingest` are also absent from the stack.

### Swarm placement and resources

- **GPU services** (`asr-primary`, `tts-primary`) are constrained to
  `node.labels.gpu == true` and request one NVIDIA GPU via:

  ```yaml
  reservations:
    generic_resources:
      - discrete_resource_spec: { kind: "NVIDIA-GPU", value: 1 }
  ```

- **Infra and manager-facing services** (`postgres`, `redis`, `gateway`, `tts-gateway`,
  `admin`) are constrained to `node.role == manager`.
- **All other model services and workers** are constrained to `node.role == worker`.
- The `x-sap-worker-deploy` YAML anchor (`&sap-worker-deploy`) sets the restart policy,
  update config, and `node.role == worker` placement for the pipeline workers.
  `transcribe-worker` overrides the anchor with `replicas: 2`.

### Swarm mounts, configs, secrets, volumes

- **`sap_voices`** is an external Docker config mounted read-only at
  `/etc/sap/voices.toml` in `tts-gateway` (create it before deploy).
- **`better_auth_secret`** is an external Docker secret mounted into `admin` and exposed
  via `BETTER_AUTH_SECRET_FILE`.
- **Volumes** (bind mounts on the host):
  - `sap-postgres-data` -> `/var/lib/sap/postgres`
  - `sap-redis-data` -> `/var/lib/sap/redis`
  - `sap-models` -> `/var/lib/sap/models` (read-only in model services)
  - `sap-audio` -> `/tmp/sap-audio` (shared audio volume, read-write)
- **Network**: `sap-net` overlay, `attachable: true`.

## Implemented but not wired (open gap)

Three services are implemented with full source and config but have **no Dockerfile** and
are **not present** in either `docker/docker-compose.yml` or `docker/docker-stack.yml`:

| Service | Source | Dockerfile | In compose/stack |
|---|---|---|---|
| `voice-agent-gateway` | `services/voice-agent-gateway` | no | no |
| `live-correction-worker` | `services/live-correction-worker` | no | no |
| `fallback-ingest` | `services/fallback-ingest` | no | no |

- `voice-agent-gateway`: conversation/voice-agent WebSocket gateway, default port 8091.
  Wraps the live gateway and TTS gateway. See
  [docs/voice-agent.md](voice-agent.md) and [docs/tts.md](tts.md).
- `live-correction-worker`: rolling-correction pass for live sessions. Subscribes to
  `session:*:turns`, retranscribes the trailing window with `asr-primary`, and publishes
  correction spans. Uses `SapConfig` plus `CORRECTION_*` env vars.
- `fallback-ingest`: HTTP chunk ingestion with Bearer auth (`sap-auth`). Default port 3200,
  `AUDIO_ROOT` default `/data/audio`.

This gap is documented rather than fixed here. If you deploy these services, add Dockerfiles
and compose/stack entries (including the `sap_voices` config and a GPU reservation for
`tts-primary` if it runs behind the voice agent). Note the compose port collision above
before adding `live-gateway` or `voice-agent-gateway` to a host that already runs
`dlq-worker`.

## TTS and voice-agent deployment

The TTS tier has three services:

- `tts-primary` (Qwen3-TTS, vLLM, **GPU**) on host 8010.
- `tts-fallback` (Chatterbox multilingual) on host 8011.
- `tts-gateway` on 3120, routing primary/fallback with a hard error when both fail.

The voice agent (`voice-agent-gateway`, port 8091) is **not** in Compose or Swarm yet. When
deployed it sits in front of `live-gateway` (default `http://localhost:8090`) and
`tts-gateway` (default `http://localhost:3120`).

Mounted config surfaces for TTS and voice-agent:

- `voices.toml`: mounted read-only at `/etc/sap/voices.toml` in `tts-gateway`
  (Compose bind-mount, Swarm `sap_voices` config). Holds the voice preset catalog.
- `live.time_alignment` and voice-agent `barge_in_auto_cancel` are **environment knobs**,
  not TOML files. They are set via `LIVE__TIME_ALIGNMENT` and
  `VOICE_AGENT__BARGE_IN_AUTO_CANCEL_DEFAULT` respectively. See
  [docs/configuration.md](configuration.md).

## Configuration

Configuration is loaded from `sap.toml` plus `SAP_`-prefixed env vars (via `figment`), with
per-service env vars layered on top. Full reference:
[docs/configuration.md](configuration.md).

Two things to remember when overriding config in Compose/Swarm:

- The model-service URL defaults are `127.0.0.1` and **must** be overridden inside the
  Docker network. Compose/Swarm already set the correct service-name URLs.
- Some workers read `REDIS_URL`/`POSTGRES_URL` directly while `SapConfig` services read
  `SAP_REDIS_URL`/`SAP_POSTGRES_URL`. See the "Known inconsistency" section of the config
  doc.

## Scaling

Scaling is manual (per PRD, autoscaling is a non-goal):

```bash
# Swarm
docker service scale sap_transcribe-worker=3
docker service scale sap_diarize-worker=2

# Compose
docker compose up -d --scale transcribe-worker=3
```

Workers are stateless beyond Redis/Postgres, so replicas are safe. The shared volume must
be accessible from every replica's node. `transcribe-worker` already runs 2 replicas in the
Swarm stack.

## Monitoring

- **Health endpoints**: each service exposes `/health` (gateway/models on their port,
  workers on `HEALTH_PORT`, admin on `/api/health`, `dlq-worker` on `DLQ_PORT`).
- **Swarm**: `docker service ls` (check `REPLICAS`), `docker service logs sap_<svc>`.
- **Redis**: `redis-cli INFO`, PEL sizes via `XPENDING`, backlog via `XLEN q:preprocess`,
  dead-letter via `XLEN q:dead-letter`.
- **Postgres**: `jobs` table `error_message` column (note: job state currently lives in
  Redis; see [docs/runbook.md](runbook.md)).

## Backup

- **Postgres**: `pg_dump -U sap -d sap > sap.sql`; restore with `psql`.
- **Redis**: enable AOF or RDB snapshots (`save`/`appendonly yes`) and back up the
  `.rdb`/`.aof` files.
- **Model weights**: baked into the service images (or in the `sap-models` volume); no
  separate backup needed.

## Airgapped builds

Model images can be built without internet access. See
[docs/airgapped-build.md](airgapped-build.md) for the full procedure; the image names there
map to the `sap-<service>:latest` tags the Swarm stack references.

## TLS

TLS termination is **out of scope** for the MVP. Terminate HTTPS at a reverse proxy
(nginx/traefik/ALB) in front of the gateway (3000), admin (3001), and the WebSocket entry
points (`live-gateway`, `tts-gateway`, `voice-agent-gateway`), and pass
`BETTER_AUTH_URL`/`CORS_ORIGIN` with the `https` origin.
