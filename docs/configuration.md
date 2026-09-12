# SAP Configuration

SAP services are configured via **`sap.toml` + `SAP_`-prefixed environment variables** (through `sap_core::config::SapConfig`) plus a small set of service-specific env vars. Configuration is **never baked into images** — it is supplied at runtime via the environment (or a mounted `sap.toml`).

## Loading order

`SapConfig::load()` merges (later wins):

1. `sap.toml` (figment TOML file in the working directory)
2. `SAP_`-prefixed environment variables

## `SapConfig` fields

| Field | Env var | Default |
|---|---|---|
| `redis_url` | `SAP_REDIS_URL` | *required — no default* |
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

## Service-specific env vars

Read directly via `std::env::var` (not `SAP_`-prefixed):

| Env var | Services | Purpose |
|---|---|---|
| `PORT` | gateway, model services, live services | HTTP bind port |
| `HEALTH_PORT` | all stage workers | `/health` liveness port (9101–9107) |
| `WHISPER_MODEL_PATH` | asr-secondary | Whisper ONNX model dir |
| `PARAKEET_MODEL_PATH` | asr-tertiary | Parakeet-TDT ONNX model dir |
| `SEGMENTATION_MODEL_PATH` / `EMBEDDING_MODEL_PATH` | diarization | pyannote / 3D-Speaker model dirs |
| `MODEL_PATH` | asr-primary, tts-primary | Qwen3-ASR / Qwen3-TTS weights |
| `FINETUNE_PATH` | tts-fallback | Chatterbox fine-tune dir |
| `TTS_PRIMARY_URL` / `TTS_FALLBACK_URL` | tts-gateway | upstream TTS service URLs |
| `TTS_VOICES_PATH` | tts-gateway | voice catalog TOML path |
| `DLQ_PORT` | dlq-worker | health/HTTP port (8090) |
| `LIVE_FALLBACK_MODEL_PATH` | asr-live-fallback | live fallback model dir |
| `ZIPFORMER_EN_MODEL_PATH` | asr-live-fast-en | English Zipformer model dir |

## Docker network vs localhost defaults

The `SapConfig` defaults (`127.0.0.1:8000..8003`) are for **local (non-Docker) development**. Inside the Docker network, services must be given container hostnames:

| Service | Docker-internal URL |
|---|---|
| asr-primary | `http://asr-primary:8000` |
| asr-secondary | `http://asr-secondary:8080` |
| asr-tertiary | `http://asr-tertiary:8080` |
| diarization | `http://diarization:8080` |
| tts-primary | `http://tts-primary:8000` |
| tts-fallback | `http://tts-fallback:8000` |
| tts-gateway | `http://tts-gateway:3120` |

The dev compose and Swarm stack set these via `SAP_ASR_*_URL` / `SAP_DIARIZATION_URL`.

## Known inconsistency (to be resolved)

Config loading is **inconsistent** across services today:

- **`SapConfig`** (`sap.toml` + `SAP_*`): `gateway`, `preprocess`, `transcribe`, `diarize`, `escalate-reconcile`.
- **Direct env** (`REDIS_URL` / `POSTGRES_URL`): `align-merge`, `finalize`, `dlq`, `speaker-label`.

`REDIS_URL` is **not** read by `SapConfig` (which expects `SAP_REDIS_URL`). The compose/stack files therefore set `SAP_REDIS_URL` for `SapConfig` services and `REDIS_URL` for direct-env services — correct but confusing.

**Recommended cleanup** (tracked in DISCOVERIES.md): standardize on `SAP_*` by migrating `align-merge`, `finalize`, `dlq`, `speaker-label` to read `SAP_REDIS_URL` (and `SAP_POSTGRES_URL` / `SAP_SHARED_VOLUME_PATH` where applicable), then drop `REDIS_URL` from compose/stack.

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

> Note: the `docker/config/*.toml` files are legacy placeholder stubs from before the env-var convention was settled. They are **not** read by any service and are **not** mounted at runtime.
