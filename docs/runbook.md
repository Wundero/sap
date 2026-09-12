# Operations Runbook

Operational guide for the SAP speech platform: the asynchronous batch pipeline,
the live transcription system, streaming TTS, and the voice agent. Assumes the
stack is deployed via Docker Compose (dev) or Docker Swarm (prod). See
[docs/deployment.md](deployment.md) for the service inventory and
[docs/architecture.md](architecture.md) for system design.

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
# gateways and admin
curl -fsS http://localhost:3000/health       # gateway (async HTTP API)
curl -fsS http://localhost:3001/api/health   # admin dashboard
curl -fsS http://localhost:8090/health       # live-gateway (see port collision note)
curl -fsS http://localhost:3120/health       # tts-gateway
# curl -fsS http://localhost:8091/health     # voice-agent-gateway (not wired yet; see below)

# model services
curl -fsS http://localhost:8000/health       # asr-primary
curl -fsS http://localhost:8001/health       # asr-secondary (container 8080)
curl -fsS http://localhost:8002/health       # asr-tertiary (container 8080)
curl -fsS http://localhost:8003/health       # diarization (container 8080)
curl -fsS http://localhost:8004/health       # asr-live-fallback (container 8080)
curl -fsS http://localhost:8005/health       # asr-live-fast-en (container 8080)
curl -fsS http://localhost:8010/health       # tts-primary (container 8000)
curl -fsS http://localhost:8011/health       # tts-fallback (container 8000)

# workers (internal-only; probe from inside the container)
docker compose exec preprocess-worker        curl -fsS http://localhost:9101/health
docker compose exec diarize-worker           curl -fsS http://localhost:9102/health
docker compose exec transcribe-worker        curl -fsS http://localhost:9103/health
docker compose exec align-merge-worker       curl -fsS http://localhost:9104/health
docker compose exec escalate-reconcile-worker curl -fsS http://localhost:9105/health
docker compose exec speaker-label-worker     curl -fsS http://localhost:9106/health
docker compose exec finalize-worker          curl -fsS http://localhost:9107/health
```

Worker health ports 9101-9107 are internal only and not published to the host.
The `live-correction-worker` has no HTTP port; it is a Redis pub/sub worker (see
the rolling-correction section below).

### Redis

```bash
redis-cli INFO                          # memory, keyspace
redis-cli XPENDING q:transcribe-primary - + 10   # in-flight PEL entries
redis-cli XLEN q:preprocess             # backlog depth
redis-cli XLEN q:dead-letter            # failed jobs awaiting drain
redis-cli XINFO GROUPS q:finalize       # consumer-group lag
```

The `q:*` streams belong to the async pipeline. The live system and voice agent
use Redis pub/sub instead of streams; see the sections below for
`session:*:turns`, `session:*:corrections`, and `conversation:*:agent_audio`.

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
below. Live session hashes (`session:*`), conversation hashes (`conversation:*`), and
correction trigger keys (`correction:*`) also accumulate and are swept by different
mechanisms (see the retention and live-system sections).

### Postgres connection issues

Check pool size and connection limits: `SELECT count(*) FROM pg_stat_activity;`. The
speaker-label worker uses a bounded `PgPool` (max 5 in dev).

### GPU not detected

On the `asr-primary` node: `nvidia-smi`, then `docker info | grep Runtime` to confirm the
NVIDIA runtime is registered. Ensure the `gpu=true` node label is set and the service's
`generic_resources` reservation matches. The same applies to `tts-primary`, which also
reserves a GPU.

### Shared volume not mounted

Verify `/tmp/sap-audio` (or `SAP_SHARED_VOLUME_PATH`) is mounted identically on every worker
node and writable: `docker exec sap_preprocess-worker ls -ld /tmp/sap-audio`. A missing
mount manifests as gateway `500` on submit ("failed to create directory"). The same volume
holds live recordings under `live/` and TTS audio, so a partial mount also breaks the live
and TTS paths.

## Config changes

1. Edit `docker/config/{service}.toml` (or the env vars in the compose/stack file).
2. **Compose**: `docker compose up -d --force-recreate <service>`.
3. **Swarm**: `docker config create sap_<service>_config_v<N> …`, update the stack to
   reference the new config, then `docker stack deploy -c docker/docker-stack.yml sap`.

Note: the `docker/config/*.toml` files (including `live-gateway.toml`,
`tts-gateway.toml`, `fallback-ingest.toml`, `live-correction.toml`) are placeholder stubs
from before the env-var convention was settled. They are **not** read by any service and are
**not** mounted at runtime. The single exception is `voices.toml`, which IS mounted into
`tts-gateway` (see the TTS section). Change behavior via env vars in the compose/stack file
instead; the full reference is [docs/configuration.md](configuration.md).

## Backup / recovery

### Postgres

```bash
pg_dump -U sap -d sap -Fc > sap-$(date +%F).dump
# restore:
pg_restore -U sap -d sap --clean sap-<date>.dump
```

### Redis

Enable persistence (`appendonly yes` or `save 60 1000`) and back up the `.rdb`/`.aof` file.
Restore by stopping Redis, replacing the file, and starting it. Note that live session
state, conversation state, and correction trigger state all live in Redis, so Redis backup
covers them too.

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

Live session recordings are handled separately by the unclaimed-session reaper (see the
live-system section below); TTS audio written to the shared volume under the TTS gateway is
not yet swept.

## Live system troubleshooting

The live system streams audio over WebSocket and hands the recording to the async pipeline
on submit. Architecture and endpoint reference: [docs/live-architecture.md](live-architecture.md)
and [docs/live-api.md](live-api.md).

### live-gateway health

```bash
curl -fsS http://localhost:8090/health   # live-gateway (Compose)
```

The `/health` response includes subsystem status (VAD, LID, model router). A failing or
missing LID model is not fatal: the gateway degrades to routing every turn to the fallback
model.

**Port collision gotcha**: in `docker/docker-compose.yml`, both `dlq-worker` and
`live-gateway` map host port **8090**. On a single host one of the two fails to bind, and
Compose does not detect the conflict at parse time. Do not assume both are reachable on 8090
simultaneously; remap one (for example give `live-gateway` `3100:8090`). The Swarm stack does
not define `live-gateway` at all, so the collision is a Compose-only issue.

### Per-session Redis keys and recording paths

Each live session is a Redis hash at `session:{session_id}` with fields `state`,
`created_at` (RFC3339), `access_token_hash`, and `config` (JSON), plus `closed_at` once
closed. Related keys:

| Key | Purpose |
|---|---|
| `session:{session_id}` | Session hash (state, timestamps, config). |
| `session:{session_id}:handoff` | Stored handoff config for submit-for-processing. |
| `session:{session_id}:job_id` | Pre-allocated job id (submit while open). |
| `refresh_token:{hex}` | Opaque refresh token, with TTL. |
| `correction:{session}:{stream}:{channel}:trigger` | Correction trigger accumulator state. |

Recordings live on the shared volume under `live/{session_id}/`:

```
live/{session_id}/{stream_id}/{channel}.raw   # per-track recording
live/{session_id}/manifest.json               # multi-stream manifest
live/{session_id}/recording.raw               # legacy single-track session
```

Inspect a session directly:

```bash
redis-cli HGETALL session:<id>               # state, created_at, config
redis-cli GET session:<id>:handoff           # pending handoff, if any
ls -la /tmp/sap-audio/live/<id>/             # recordings + manifest
```

### Stream and consumer checks

The live ASR tiers are WebSocket services, not Redis streams. Check both are reachable and
the fallback path is wired:

```bash
curl -fsS http://localhost:8005/health    # asr-live-fast-en
curl -fsS http://localhost:8004/health    # asr-live-fallback
```

Turn finalization and corrections flow over Redis pub/sub. Watch for traffic with a short
subscription (interrupt to exit):

```bash
redis-cli PSUBSCRIBE 'session:*:turns'         # turn events (turn_end publishes here)
redis-cli SUBSCRIBE session:<id>:corrections   # corrections for one session
```

No `turn_end` traffic while clients are actively streaming indicates the turn detector is
stalled, the model connection dropped, or LID is misrouted. A `session:{id}:turns` message
with no matching `session:{id}:corrections` means either rolling correction is disabled for
that session or the correction worker is not running.

### Unclaimed-session reaper

The reaper sweeps sessions in `closed` state whose `closed_at` is older than
`unclaimed_session_ttl_seconds` (default `3600`, validated to `[3600, 86400]`), deleting the
recording directory and tombstoning the session as `expired` (tombstone TTL 1h). It scans
every `reaper_interval_seconds` (default `300`).

Sessions in `awaiting_close_and_process` or `submitted` are never expired. A session stuck in
`closed` forever usually means it was never submitted and the reaper has not yet passed its
TTL. Tune via `LIVE__REAPER__UNCLAIMED_SESSION_TTL_SECONDS` and
`LIVE__REAPER__REAPER_INTERVAL_SECONDS`. Out-of-range TTL values fail startup.

### Multi-stream alignment drift

Cross-stream alignment anchors each track on its first-chunk server receive instant. The
earliest-arriving track is the session epoch (offset `0`); every other track's
`start_offset_seconds` is its first-seen instant relative to that epoch. See
[docs/live-architecture.md](live-architecture.md#cross-stream-alignment).

`live.time_alignment` selects the strategy: `receive_time` (default) or `client_timestamp`.
The current frame format carries no client timestamp, so `client_timestamp` **degrades to
receive-time**; it is kept as a config seam for a future framing amendment. Do not set
`client_timestamp` expecting clock-based alignment today.

Diagnose drift by inspecting the manifest after a session closes:

```bash
cat /tmp/sap-audio/live/<id>/manifest.json   # per-channel start_offset_seconds
```

Large or inconsistent `start_offset_seconds` across channels means the tracks started at
different wall-clock times (late-joining streams) and will be zero-padded on handoff. This
is expected behavior for receive-time anchoring, not a fault, unless a track shows an offset
that clearly does not match its actual join time.

## TTS troubleshooting

The TTS tier is a gateway over two model services. API and behavior:
[docs/tts.md](tts.md).

### Health

```bash
curl -fsS http://localhost:3120/health    # tts-gateway
curl -fsS http://localhost:8010/health    # tts-primary (container 8000, GPU)
curl -fsS http://localhost:8011/health    # tts-fallback (container 8000)
```

### Cancellation lag

Cancellation is **in-process only**: the registry is a `watch`-channel map keyed by
`tts_request_id` inside the `tts-gateway` process, not Redis-backed. Auto-cancel therefore
only works when the cancel request (`POST /v1/tts/stream/{id}/cancel`) lands on the same
replica as the in-flight synthesis. Today `tts-gateway` runs `replicas: 1`, so this holds,
but it breaks the moment you scale beyond one replica. Keep `tts-gateway` at a single replica
until a Redis-backed cancellation registry exists.

Symptom: cancel returns `404 {"error":"unknown tts_request_id"}` while audio keeps streaming.
Either the request already completed (and the registry entry was removed) or the cancel hit a
different replica. Confirm in-flight count indirectly by checking whether the stream is still
producing audio.

### Upstream 502s

`502` means the upstream synthesis failed for a request the gateway considered valid. Check
`tts-primary` and `tts-fallback` logs for the underlying error, then their `/health`. The
gateway requests `response_format=wav` and `stream=true` against upstream
`POST /v1/audio/speech`; a tier that is not actually streaming-capable will 502 here.

### Unsupported-language 400s

A language covered by neither tier returns
`400 "language not supported by either configured model: {lang}"`. A language that detection
cannot determine returns `400 "could not determine language"`. An unknown voice id returns
`400 "unknown voice id: {id}"`. The coverage set is a documented placeholder, not a validated
capability matrix; treat these as config/catalog questions rather than crashes.

### voices.toml mount

The voice catalog is loaded from `TTS_VOICES_PATH` (Compose/Swarm mount it at
`/etc/sap/voices.toml`). If the file is missing or unreadable, the gateway logs a warning and
falls back to the built-in placeholder catalog (the same three voices: `agent-default`,
`agent-warm`, `agent-calm`). A missing mount does not crash the service.

Inspect the shipped catalog:

```bash
cat docker/config/voices.toml
docker compose exec tts-gateway cat /etc/sap/voices.toml   # confirm the mount landed
```

`docker/config/voices.toml` is placeholder content pending catalog finalization. In Swarm the
file is provided via the external `sap_voices` config; create it before deploy with
`docker config create sap_voices docker/config/voices.toml`.

## Voice agent troubleshooting

The voice agent wraps a live session in a conversation state machine and fans out client and
admin WebSocket streams. State machine and event reference:
[docs/voice-agent.md](voice-agent.md).

### Deployment status

`voice-agent-gateway` (default port 8091) is **not** in `docker/docker-compose.yml` or
`docker/docker-stack.yml`, and has **no Dockerfile**. It is not deployed by either bring-up
path. To run it, build and start it directly (it binds 8091 and reaches `live-gateway` at
`http://localhost:8090` and `tts-gateway` at `http://localhost:3120`), or add a Dockerfile and
a compose/stack entry first. Do not assume `curl localhost:8091/health` answers on a stock
deployment.

```bash
# if/when wired in:
curl -fsS http://localhost:8091/health    # voice-agent-gateway
```

### Conversation Redis hash

Each conversation is a Redis hash at `conversation:{id}` with a single `record` field holding
the JSON-serialized `ConversationRecord` (conversation id, wrapped `session_id`, access token,
state, wake phrases, tolerance, end-of-thought mode, barge-in flag, timestamps).

```bash
redis-cli HGET conversation:<id> record   # full record, JSON
```

### State stuck in the wrong phase

Three states: `listening_for_wake`, `conversation_active`, `stopped` (terminal). Allowed
transitions are `listening_for_wake → conversation_active`, `listening_for_wake → stopped`,
and `conversation_active → stopped`. With no `wake_phrases`, a conversation starts directly
in `conversation_active`.

A conversation that never leaves `listening_for_wake` is a wake-phrase problem (see below). A
conversation that never reaches `stopped` after `auto_stop` should fire suggests the
end-of-thought threshold is too long or `turn_end` events stopped arriving. A conversation in
`stopped` can still show activity because `stopped` does not close the underlying live
session; its lifecycle continues independently.

### Wake-phrase false negatives

Matching runs over `partial_text`/`final_text` with a fuzzy tolerance (default `0.3`, clamped
`0.0..=1.0`). If the wake phrase is not recognized, lower `wake_phrase_tolerance` in the
create request (or `VOICE_AGENT__DEFAULT_WAKE_PHRASE_TOLERANCE`). A tolerance of `0.0` is
exact containment. Remember the algorithm still requires containment even at tolerance `1.0`,
so arbitrary short text will not match; the phrase must appear (or be within Levenshtein
distance) of some substring.

### Barge-in false positives

Barge-in is a VAD speech-onset edge while agent audio is active. Agent audio is inferred two
ways: from pub/sub `conversation:{id}:agent_audio` payloads (with a **1000 ms no-audio tail**)
or from admin `agent_audio_started` / `agent_audio_ended` commands. The 1000 ms tail means the
bridge considers agent audio "active" for a full second after the last audio chunk, so a user
who starts speaking during that tail triggers a spurious `barge_in`. If you see phantom
barge-ins right after agent audio ends, this tail is the cause. Tighten the admin signaling
(`agent_audio_ended` the moment playback truly stops) rather than expecting the tail to match
exact playback timing.

### Barge-in auto-cancel does nothing

Auto-cancel requires the bridge to know the in-flight `tts_request_id`. That id only becomes
known when the admin announces it via the `agent_audio_started` command (Phase 20 publishes
raw audio bytes with no request id, so the gateway cannot discover it). If `agent_audio_started`
never fires, `barge_in_auto_cancel` silently cannot cancel. Ensure the admin sends
`agent_audio_started` with the `tts_request_id` before playback, and `agent_audio_ended` after.
Auto-cancel also depends on the TTS cancellation caveats above (single replica).

### End-of-thought threshold

End-of-thought fires once `end_of_thought_silence_threshold_seconds` (default `8.0`) of
silence elapse after a `turn_end` with no new `turn_start`. `signal_only` (default) emits
`end_of_thought` on the admin stream and leaves the conversation active; `auto_stop` stops it.
If end-of-thought fires too eagerly, raise the threshold; if it never fires, check that
`turn_end` events are flowing (see the live turn pub/sub check above).

## Rolling correction and multi-stream

Rolling correction re-decodes trailing audio windows with `asr-primary` and publishes
character-offset correction spans back to clients. Details:
[docs/live-architecture.md](live-architecture.md#rolling-correction).

### Data flow

- The `live-correction-worker` PSUBSCRIBEs to `session:*:turns` (published by the gateway at
  each turn end).
- It accumulates turns per `(session, stream, channel)` track and fires a window on a
  cumulative-duration (`window_lifetime`) or turn-count (`turn_count`) threshold.
- Corrections are published to `session:{id}:corrections`, which the gateway's
  `CorrectionRelay` relays to the owning session's clients.

The worker has no HTTP port and is **not** in Compose or Swarm, and has no Dockerfile. If
rolling correction is enabled but no corrections appear, the worker is not running.

### Trigger and lock keys

Per-track trigger state persists at
`correction:{session}:{stream}:{channel}:trigger` (JSON accumulator) so accumulation survives
worker restarts. A short-lived distributed lock at
`correction:{session}:{stream}:{channel}:lock` (`SET NX EX`, 30s TTL) prevents two workers
from correcting the same window simultaneously. Inspect:

```bash
redis-cli GET correction:<session>:<stream>:<channel>:trigger
redis-cli --scan --pattern 'correction:*'
```

### Alignment drift in correction

Correction windows are extracted from the per-track recording using the same receive-time
anchoring as the rest of the live system. Because `client_timestamp` currently degrades to
receive-time, window timestamps are server-receive-based, not client-clock-based. If
corrections land on the wrong audio region, suspect cross-stream drift (see the multi-stream
alignment section above) rather than the correction diff itself.
