# SAP Configuration

SAP services are configured through **`sap.toml` + `SAP_`-prefixed environment variables**
(via `sap_core::config::SapConfig`), layered with per-service env vars. Configuration is
**never baked into images**. It is supplied at runtime via the environment or a mounted
`sap.toml`.

## Loading order

`SapConfig::load()` merges (later wins):

1. `sap.toml` (figment TOML file in the working directory)
2. `SAP_`-prefixed environment variables

Figment maps the `SAP_` prefix onto the struct field names. `SAP_REDIS_URL` sets
`redis_url`, `SAP_MAX_HTTP_WAIT_SECONDS` sets `max_http_wait_seconds`, and so on. The
prefix and underscore-to-field mapping is exact; there is no case folding.

## `SapConfig` fields

Used by `gateway`, `live-gateway`, `tts-gateway`, `voice-agent-gateway`, and
`live-correction-worker` (each loads `SapConfig` for the Redis URL and shared volume, then
adds its own layer). Also used by `preprocess-worker`, `diarize-worker`,
`transcribe-worker`, and `escalate-reconcile-worker`.

| Field | Env var | Default |
|---|---|---|
| `redis_url` | `SAP_REDIS_URL` | *required, no default* |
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

## live-gateway

`live-gateway` loads `SapConfig`, then reads a `LIVE__`-prefixed environment section with
`__` as the nesting separator. `LIVE__TURN_DETECTOR__SILENCE_THRESHOLD_MS` maps to
`live.turn_detector.silence_threshold_ms`, and so on. All `LIVE__*` fields default, so the
gateway starts with graceful degradation (no LID means every turn routes to the fallback
model).

| Env var | Field | Default |
|---|---|---|
| `PORT` | `port` | `3100` |
| `SAP_REDIS_URL` | `redis_url` | *required via SapConfig* |
| `SAP_SHARED_VOLUME_PATH` | `shared_volume_root` | `/tmp/sap-audio` |
| `SAP_ALLOW_PRIVATE_WEBHOOK_URLS` | `allow_private_webhook_urls` | `false` (`1`/`true` enables) |
| `LIVE__TIME_ALIGNMENT` | `live.time_alignment` | `receive_time` (or `client_timestamp`) |
| `LIVE__TURN_DETECTOR__SILENCE_THRESHOLD_MS` | `live.turn_detector.silence_threshold_ms` | `800` |
| `LIVE__TURN_DETECTOR__LID_BUFFER_SECS` | `live.turn_detector.lid_buffer_secs` | `1.0` |
| `LIVE__TURN_DETECTOR__SAMPLE_RATE` | `live.turn_detector.sample_rate` | `16000` |
| `LIVE__LID__ENCODER_PATH` | `live.lid.encoder_path` | *empty (disables LID)* |
| `LIVE__LID__DECODER_PATH` | `live.lid.decoder_path` | *empty (disables LID)* |
| `LIVE__LID__MIN_CONFIDENCE` | `live.lid.min_confidence` | `0.5` |
| `LIVE__LID__SAMPLE_RATE` | `live.lid.sample_rate` | `16000` |
| `LIVE__MODEL_ROUTER__FALLBACK_URL` | `live.model_router.fallback_url` | `ws://127.0.0.1:8004/stream` |
| `LIVE__MODEL_ROUTER__FAST_LANGUAGES__<LANG>` | `live.model_router.fast_languages.<lang>` | *none* |
| `LIVE__MODEL_ROUTER__MIN_LID_CONFIDENCE` | `live.model_router.min_lid_confidence` | `0.5` |
| `LIVE__REAPER__UNCLAIMED_SESSION_TTL_SECONDS` | `live.reaper.unclaimed_session_ttl_seconds` | `3600` |
| `LIVE__REAPER__REAPER_INTERVAL_SECONDS` | `live.reaper.reaper_interval_seconds` | `300` |

Notes:

- `LIVE__TIME_ALIGNMENT` accepts `receive_time` (default) or `client_timestamp`. The
  current frame format carries no client timestamp, so `client_timestamp` degrades to
  `receive_time`; it is retained as a config seam for a future framing amendment.
- `live.reaper.unclaimed_session_ttl_seconds` is validated to the range `[3600, 86400]`;
  values outside it fail startup.
- `LIVE__MODEL_ROUTER__FAST_LANGUAGES__EN` (uppercase language code) maps to the
  `fast_languages` map key `en`.

## tts-gateway

`tts-gateway` loads `SapConfig` for `redis_url` and `shared_volume_path`, then reads plain
`TTS_*` and `PORT` env vars.

| Env var | Field | Default |
|---|---|---|
| `PORT` | `port` | `3120` |
| `SAP_REDIS_URL` | `redis_url` | *required via SapConfig* |
| `SAP_SHARED_VOLUME_PATH` | `shared_volume_path` | `/tmp/sap-audio` |
| `TTS_PRIMARY_URL` | `tts_primary_url` | `http://127.0.0.1:8010` |
| `TTS_FALLBACK_URL` | `tts_fallback_url` | `http://127.0.0.1:8011` |
| `TTS_VOICES_PATH` | `voices_path` | `voices.toml` |
| `TTS_UPSTREAM_TIMEOUT_SECONDS` | `upstream_timeout_seconds` | `120` |

## voice-agent-gateway

`voice-agent-gateway` loads `SapConfig` for `redis_url` (falling back to
`redis://127.0.0.1:6379/` when it cannot load, for local test ergonomics), then reads
plain `PORT`/`LIVE_GATEWAY_URL`/`TTS_GATEWAY_URL`/`PUBLIC_BASE_URL` plus a
`VOICE_AGENT__`-prefixed section.

| Env var | Field | Default |
|---|---|---|
| `PORT` | `port` | `8091` |
| `SAP_REDIS_URL` | `redis_url` | `redis://127.0.0.1:6379/` fallback |
| `LIVE_GATEWAY_URL` | `live_gateway_url` | `http://localhost:8090` |
| `TTS_GATEWAY_URL` | `tts_gateway_url` | `http://localhost:3120` |
| `PUBLIC_BASE_URL` | `public_base_url` | `ws://localhost:8091` |
| `VOICE_AGENT__DEFAULT_WAKE_PHRASE_TOLERANCE` | `default_wake_phrase_tolerance` | `0.3` |
| `VOICE_AGENT__DEFAULT_END_OF_THOUGHT_SILENCE_SECONDS` | `default_end_of_thought_silence_seconds` | `8.0` |
| `VOICE_AGENT__BARGE_IN_AUTO_CANCEL_DEFAULT` | `barge_in_auto_cancel_default` | `true` |

The `VOICE_AGENT__` section uses `__` nesting like `live-gateway` does.

## live-correction-worker

`live-correction-worker` loads `SapConfig` (for `redis_url`, `shared_volume_path` as the
audio volume, and `asr_primary_url`), then reads `CORRECTION_*` env vars. It has no HTTP
port; it is a Redis pub/sub worker.

| Env var | Field | Default |
|---|---|---|
| `SAP_REDIS_URL` | `redis_url` | *required via SapConfig* |
| `SAP_SHARED_VOLUME_PATH` | `audio_volume_path` | `/tmp/sap-audio` |
| `SAP_ASR_PRIMARY_URL` | `asr_primary_url` | `http://127.0.0.1:8000` |
| `CORRECTION_DEFAULT_WINDOW_LIFETIME_SECONDS` | `default_window_lifetime_seconds` | `60.0` |
| `CORRECTION_DEFAULT_TURN_COUNT` | `default_turn_count` | `10` |

The defaults are applied only when a session's `rolling_correction` config omits the mode
parameter; the per-session config (stored in the Redis hash `session:{session_id}`, field
`config`) takes precedence.

## sap-auth

`crates/sap-auth` reads its config straight from the environment (no `sap.toml`).

| Env var | Field | Default |
|---|---|---|
| `SAP_AUTH_SECRET` | `signing_key` | *required unless file is set* |
| `SAP_AUTH_SECRET_FILE` | `signing_key` (file contents) | *path to mounted secret* |
| `SAP_AUTH_ACCESS_TOKEN_TTL` | `access_token_ttl` | `7200` |
| `SAP_AUTH_REFRESH_TOKEN_TTL` | `refresh_token_ttl` | `86400` |

Resolution order: `SAP_AUTH_SECRET` wins over `SAP_AUTH_SECRET_FILE`. The key must be at
least **32 bytes**; shorter keys abort startup (fail closed). A missing, empty, or
too-short key also aborts rather than serving with a weak default.

## speaker-label-worker

`speaker-label-worker` reads plain (non-`SAP_`) env vars directly, via `std::env::var`.

| Env var | Field | Default |
|---|---|---|
| `REDIS_URL` | `redis_url` | `redis://127.0.0.1:6379` |
| `POSTGRES_URL` | `postgres_url` | *none (empty disables the pg pool)* |
| `SHARED_VOLUME_PATH` | `shared_volume` | `/tmp/sap-audio` |
| `SIMILARITY_THRESHOLD` | `similarity_threshold` | `0.7` |
| `ENROLLMENT_CONFIDENCE_FLOOR` | `enrollment_confidence_floor` | `0.95` |
| `ENROLLMENT_SAMPLE_CAP` | `enrollment_sample_cap` | `20` |
| `EXTERNAL_API_DEFAULT_CACHE_TTL` | `external_api_default_cache_ttl` | `7200` |
| `EMBEDDING_MODEL_PATH` | `embedding_model_path` | `/models/3dspeaker-embedding` |
| `HEALTH_PORT` | health listen port | `9106` |

## fallback-ingest

`fallback-ingest` reads `PORT`, `AUDIO_ROOT`, and the `sap-auth` env vars.

| Env var | Field | Default |
|---|---|---|
| `PORT` | HTTP bind port | `3200` |
| `AUDIO_ROOT` | audio storage root | `/data/audio` |
| `SAP_AUTH_SECRET` / `SAP_AUTH_SECRET_FILE` | Bearer signing key | *required via sap-auth* |

## Model services

Each model service is a Python HTTP service (`serve.py` for `asr-primary`, `tts-primary`,
`tts-fallback`; Rust `main.rs` for the rest). They read model paths and `PORT` from the
environment.

| Service | Model env var | Default | `PORT` default |
|---|---|---|---|
| asr-primary | `MODEL_PATH` | `/models/qwen3-asr-1.7b` | `8000` |
| asr-secondary | `WHISPER_MODEL_PATH` | *(set by compose)* | `8080` |
| asr-tertiary | `PARAKEET_MODEL_PATH` | *(set by compose)* | `8080` |
| diarization | `SEGMENTATION_MODEL_PATH` + `EMBEDDING_MODEL_PATH` | *(set by compose)* | `8080` |
| asr-live-fallback | `LIVE_FALLBACK_MODEL_PATH` | *(set by compose)* | `8080` |
| asr-live-fast-en | `ZIPFORMER_EN_MODEL_PATH` | *(set by compose)* | `8080` |
| tts-primary | `MODEL_PATH` | `/models/qwen3-tts-1.7b` | `8000` |
| tts-fallback | `MODEL_PATH` + `FINETUNE_PATH` | `/models/chatterbox-multilingual-v3`, `/models/chatterbox-finetunes` | `8000` |

The Compose and Swarm files set the correct paths and ports explicitly. `diarization` uses
two env vars: `SEGMENTATION_MODEL_PATH` (pyannote) and `EMBEDDING_MODEL_PATH`
(3D-Speaker).

## voices.toml schema

`tts-gateway` reads the voice preset catalog from `TTS_VOICES_PATH` (Compose/Swarm mount it
at `/etc/sap/voices.toml`). Schema: a TOML array of `[[voices]]` tables, each with `id`,
`primary`, and `fallback`. `primary` is the Qwen3-TTS preset name, `fallback` the Chatterbox
preset name.

```toml
[[voices]]
id = "agent-default"
primary = "aiden"
fallback = "chatterbox-neutral"

[[voices]]
id = "agent-warm"
primary = "serena"
fallback = "chatterbox-warm"

[[voices]]
id = "agent-calm"
primary = "dylan"
fallback = "chatterbox-calm"
```

Three ids ship today: `agent-default`, `agent-warm`, `agent-calm`. The
`docker/config/voices.toml` copy carries a note that the catalog content is placeholder
pending Phase 20 finalization; `services/tts-gateway/config/voices.toml` is the same set
without the note.

## Docker network vs localhost defaults

The `SapConfig` defaults (`127.0.0.1:8000..8003`) are for **local (non-Docker)**
development. Inside the Docker network, services must be given container hostnames:

| Service | Docker-internal URL |
|---|---|
| asr-primary | `http://asr-primary:8000` |
| asr-secondary | `http://asr-secondary:8080` |
| asr-tertiary | `http://asr-tertiary:8080` |
| diarization | `http://diarization:8080` |
| tts-primary | `http://tts-primary:8000` |
| tts-fallback | `http://tts-fallback:8000` |
| tts-gateway | `http://tts-gateway:3120` |

The dev Compose and Swarm stack set these via `SAP_ASR_*_URL` / `SAP_DIARIZATION_URL` /
`TTS_PRIMARY_URL` / `TTS_FALLBACK_URL`.

## Known inconsistency (to be resolved)

Config loading is **inconsistent** across services today:

- **`SapConfig`** (`sap.toml` + `SAP_*`): `gateway`, `preprocess`, `diarize`, `transcribe`,
  `escalate-reconcile`, plus `live-gateway`, `tts-gateway`, `voice-agent-gateway`,
  `live-correction-worker`.
- **Direct env** (`REDIS_URL` / `POSTGRES_URL`): `align-merge`, `finalize`, `dlq`,
  `speaker-label`.

`REDIS_URL` is **not** read by `SapConfig` (which expects `SAP_REDIS_URL`). The
Compose/Swarm files therefore set `SAP_REDIS_URL` for `SapConfig` services and `REDIS_URL`
for direct-env services, which is correct but confusing. The same split applies to
`SAP_SHARED_VOLUME_PATH` vs `SHARED_VOLUME_PATH` (speaker-label) and `SAP_POSTGRES_URL` vs
`POSTGRES_URL`.

**Recommended cleanup** (tracked in DISCOVERIES.md): standardize on `SAP_*` by migrating
`align-merge`, `finalize`, `dlq`, and `speaker-label` to read `SAP_REDIS_URL` (and
`SAP_POSTGRES_URL` / `SAP_SHARED_VOLUME_PATH` where applicable), then drop the bare
`REDIS_URL`/`POSTGRES_URL`/`SHARED_VOLUME_PATH` from Compose/Swarm.

## Reference `sap.toml`

```toml
redis_url = "redis://redis:6379"
postgres_url = "postgres://sap:sap_dev@postgres:5432/sap"
shared_volume_path = "/tmp/sap-audio"
asr_primary_url = "http://asr-primary:8000"
asr_secondary_url = "http://asr-secondary:8080"
asr_tertiary_url = "http://asr-tertiary:8080"
diarization_url = "http://diarization:8080"
escalation_threshold = 0.05
qa_flag_threshold = 0.70
```

> Note: the `docker/config/*.toml` files (including `live-gateway.toml`,
> `tts-gateway.toml`, `fallback-ingest.toml`, `live-correction.toml`) are legacy
> placeholder stubs from before the env-var convention was settled. They are **not** read
> by any service and are **not** mounted at runtime. The only config file mounted at
> runtime is `voices.toml` (into `tts-gateway`).
