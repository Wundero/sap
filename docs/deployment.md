# Deployment

Two supported deployment modes: **Docker Compose** (local dev / single host) and **Docker
Swarm** (production, multi-node). Both bring up the full stack: Redis, Postgres, model
services, pipeline workers, gateway, and admin dashboard.

## Prerequisites

- Docker 24+ with Compose v2 (dev) or a Docker Swarm cluster (prod).
- For GPU transcription: an NVIDIA GPU + drivers on the `asr-primary` node.
- Model weights present under `docker/models/` (see `scripts/fetch-models.sh` and
  [docs/airgapped-build.md](airgapped-build.md)).
- For multi-node Swarm: shared storage for `/tmp/sap-audio` (NFS or equivalent) mounted
  identically on every worker node.

## Docker Compose (dev)

```bash
cd docker
docker compose up -d --build
```

Exposed ports:

| Service | Host port |
|---|---|
| gateway | 3000 |
| admin | 3001 |
| asr-primary / secondary / tertiary | 8000 / 8001 / 8002 |
| diarization | 8003 |
| asr-live-fallback / fast-en | 8004 / 8005 |
| tts-primary / tts-fallback / tts-gateway | 8010 / 8011 / 3120 |
| dlq-worker | 8090 |

Worker `/health` ports (9101–9107) are internal-only; probe them via
`docker compose exec <svc> curl localhost:<port>/health`.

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

# build + deploy
docker build -t sap-gateway:latest services/gateway
docker build -t sap-preprocess-worker:latest services/preprocess-worker
# … (one image per service; see airgapped-build.md)

docker stack deploy -c docker/docker-stack.yml sap
```

```bash
docker stack rm sap   # teardown
```

Deploy constraints: `asr-primary` and `tts-primary` are pinned to the `gpu=true` node
(`node.labels.gpu == true`); gateway/admin/infra are pinned to the manager; other workers to
any worker node.

## Configuration

Configuration is loaded from `sap.toml` + `SAP_`-prefixed env vars (via `figment`). Key
variables:

| Var | Service(s) | Default |
|---|---|---|
| `SAP_REDIS_URL` | gateway, preprocess, diarize, transcribe, escalate-reconcile | (required) |
| `SAP_SHARED_VOLUME_PATH` | gateway, preprocess, transcribe, escalate-reconcile | `/tmp/sap-audio` |
| `SAP_ASR_PRIMARY_URL` / `_SECONDARY_` / `_TERTIARY_` | transcribe, escalate-reconcile | `127.0.0.1:8000..8002` |
| `SAP_DIARIZATION_URL` | diarize | `127.0.0.1:8003` |
| `REDIS_URL` | align-merge, finalize, dlq, speaker-label | (required) |
| `POSTGRES_URL` | speaker-label | (required) |
| `EMBEDDING_MODEL_PATH` | speaker-label | `/models/3dspeaker-embedding` |
| `PORT` | gateway, model services | `3000` / `8080` |
| `HEALTH_PORT` | workers | 9101–9107 |
| `BETTER_AUTH_SECRET` | admin | (required — do not use the dev default in prod) |

Full reference: [docs/configuration.md](configuration.md). Note the model-service URL
defaults are `127.0.0.1` and **must** be overridden inside the Docker network (Compose/Stack
already set the correct service-name URLs). Some workers read `REDIS_URL`/`POSTGRES_URL`
directly rather than `SAP_REDIS_URL`/`SAP_POSTGRES_URL` — see the config doc for the
per-service mapping.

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
be accessible from every replica's node.

## Monitoring

- **Health endpoints**: each service exposes `/health` (gateway/models on their port,
  workers on `HEALTH_PORT`, admin on `/api/health`).
- **Swarm**: `docker service ls` (check `REPLICAS`), `docker service logs sap_<svc>`.
- **Redis**: `redis-cli INFO`, PEL sizes via `XPENDING`, backlog via `XLEN q:preprocess`,
  dead-letter via `XLEN q:dead-letter`.
- **Postgres**: `jobs` table `error_message` column (note: job state currently lives in
  Redis; see [docs/runbook.md](runbook.md)).

## Backup

- **Postgres**: `pg_dump -U sap -d sap > sap.sql`; restore with `psql`.
- **Redis**: enable AOF or RDB snapshots (`save`/`appendonly yes`) and back up the
  `.rdb`/`.aof` files.
- **Model weights**: baked into the service images (or in the `sap-models` volume) — no
  separate backup needed.

## TLS

TLS termination is **out of scope** for the MVP. Terminate HTTPS at a reverse proxy
(nginx/traefik/ALB) in front of the gateway (3000) and admin (3001), and pass
`BETTER_AUTH_URL`/`CORS_ORIGIN` with the `https` origin.
