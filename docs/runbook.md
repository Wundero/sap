# Operations Runbook

Operational guide for the SAP transcription pipeline. Assumes the stack is deployed via
Docker Compose (dev) or Docker Swarm (prod).

## Common operations

| Operation | Command |
|---|---|
| Deploy a stack version | `docker stack deploy -c docker/docker-stack.yml sap` |
| Scale a service | `docker service scale sap_transcribe-worker=3` |
| Rolling restart | `docker service update --force sap_gateway` |
| View logs | `docker service logs sap_gateway` (or `journald`/`docker logs`) |
| Check health | `docker service ls` (see `REPLICAS` column) |
| Composable bring-up | `docker compose -f docker/docker-compose.yml up -d --build` |

## Monitoring

### Health endpoints

```bash
curl -fsS http://localhost:3000/health      # gateway
curl -fsS http://localhost:3001/api/health  # admin
curl -fsS http://localhost:8000/health      # asr-primary (…8001–8005 for others)
# workers (internal-only):
docker compose exec preprocess-worker curl -fsS http://localhost:9101/health
```

### Redis

```bash
redis-cli INFO                          # memory, keyspace
redis-cli XPENDING q:transcribe-primary - + 10   # in-flight PEL entries
redis-cli XLEN q:preprocess             # backlog depth
redis-cli XLEN q:dead-letter            # failed jobs awaiting drain
redis-cli XINFO GROUPS q:finalize       # consumer-group lag
```

## Troubleshooting

### Job stuck in `pending`

1. Check each stage's consumer group + PEL: `redis-cli XINFO GROUPS q:preprocess`,
   `XPENDING q:preprocess - + 100`.
2. Confirm the stage worker is healthy: `docker service logs sap_preprocess-worker`.
3. A nonzero `delivery_count` in the `job:{id}` hash means redeliveries are happening — the
   stage is failing repeatedly.

### Job `failed`

1. Inspect the job hash: `redis-cli HGETALL job:<id>` — read `error_message`, `failed_stage`,
   `delivery_count`.
2. Check the failed stage's logs: `docker service logs sap_<failed_stage>`.

### Dead-letter entries

```bash
redis-cli XRANGE q:dead-letter - +      # inspect entries + job context
# drain manually after fixing the cause:
redis-cli XTRIM q:dead-letter MAXLEN 0
```

### Redis OOM

Check `maxmemory-policy`; raise the memory limit or scale Redis. Streams use
`MAXLEN ~ 10000`, but large jobs can still accumulate `job:{id}` hashes — see retention note
below.

### Postgres connection issues

Check pool size and connection limits: `SELECT count(*) FROM pg_stat_activity;`. The
speaker-label worker uses a bounded `PgPool` (max 5 in dev).

### GPU not detected

On the `asr-primary` node: `nvidia-smi`, then `docker info | grep Runtime` to confirm the
NVIDIA runtime is registered. Ensure the `gpu=true` node label is set and the service's
`generic_resources` reservation matches.

### Shared volume not mounted

Verify `/tmp/sap-audio` (or `SAP_SHARED_VOLUME_PATH`) is mounted identically on every worker
node and writable: `docker exec sap_preprocess-worker ls -ld /tmp/sap-audio`. A missing
mount manifests as gateway `500` on submit ("failed to create directory").

## Config changes

1. Edit `docker/config/{service}.toml` (or the env vars in the compose/stack file).
2. **Compose**: `docker compose up -d --force-recreate <service>`.
3. **Swarm**: `docker config create sap_<service>_config_v<N> …`, update the stack to
   reference the new config, then `docker stack deploy -c docker/docker-stack.yml sap`.

Note: the `docker/config/*.toml` files are currently placeholder stubs — services read config
from env vars. Change env values in the compose/stack file instead.

## Backup / recovery

### Postgres

```bash
pg_dump -U sap -d sap -Fc > sap-$(date +%F).dump
# restore:
pg_restore -U sap -d sap --clean sap-<date>.dump
```

### Redis

Enable persistence (`appendonly yes` or `save 60 1000`) and back up the `.rdb`/`.aof` file.
Restore by stopping Redis, replacing the file, and starting it.

### Model weights

Baked into service images (or the `sap-models` volume) — no separate backup.

## Retention

The MVP does not yet sweep completed `job:{id}` hashes or shared-volume audio. On long-running
deployments, monitor Redis memory and `/tmp/sap-audio` disk usage and clean manually:

```bash
# example: list job keys and their age, then delete old ones
redis-cli --scan --pattern 'job:*'
rm -rf /tmp/sap-audio/<old-job-id>
```

## Live system troubleshooting

See [docs/live-architecture.md](live-architecture.md) for the live system. Quick checks:

```bash
curl -fsS http://localhost:8004/health   # asr-live-fallback
curl -fsS http://localhost:8005/health   # asr-live-fast-en
```
