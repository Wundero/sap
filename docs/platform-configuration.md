# Unified platform configuration

`sap-server` reads environment variables and, when `SAP_CONFIG` points to a TOML file, that
file. Environment variables override file values.

```toml
[server]
bind = "0.0.0.0:8080"
roles = ["api", "worker"]

[database]
url = "postgres://sap:sap@postgres:5432/sap"

[embedding]
url = "http://diarization:8082" # optional; provides /embed and /diarize

[wake]
backend = "text" # or "acoustic" (requires build feature acoustic-wake and model_path)
# model_path = "/models/kws"

[agent]
llm_url = "http://llm:8000" # optional conversational replies
model = "default"
# api_key = "..."
system_prompt = "You are a concise, helpful voice assistant."

[retention]
seconds = 2592000 # optional finished-job retention; 0/omitted disables pruning

[tts]
primary_url = "http://vllm-qwen3-tts:8000" # optional
fallback_url = "http://torch-chatterbox:8001" # optional
default_voice = "default"

[worker]
asr_url = "http://onnx-whisper:8081" # Whisper, weight 0.8
asr_primary_url = "http://vllm-qwen3-asr:8000" # Qwen3-ASR, weight 1.5
asr_tertiary_url = "http://onnx-parakeet:8084" # Parakeet, weight 1.0
asr_window_ms = 30000
asr_primary_weight = 1.5
asr_secondary_weight = 0.8
asr_tertiary_weight = 1.0
diarization_url = "http://onnx-diarization:8082" # optional
concurrency = 2
queues = ["default", "premium"]

[audio]
default_destination = "local"

[audio.destinations.local]
type = "local"
root = "/var/lib/sap/audio"

[audio.destinations.archive]
type = "s3"
endpoint = "https://s3.us-east-1.amazonaws.com"
bucket = "speech-archive"
region = "us-east-1"
access_key_id = "..."
secret_access_key = "..."
# session_token = "..."
```

- `roles` is `api`, `worker`, or both. A local process can run both; production can deploy
  the same binary twice.
- `SAP_CONFIG` selects the file. Without a file, the default is one local destination
  named `local` rooted at `SAP_AUDIO_DIR` (default `./data/audio`).
- `SAP_DEFAULT_DESTINATION` overrides `audio.default_destination` and requires that the
  name exists.
- `SAP_BIND`, `SAP_ROLES`, `SAP_WORKER_CONCURRENCY`, `SAP_WORKER_ID`, `SAP_ASR_URL`, and
  `SAP_DIARIZATION_URL` override the matching file values. `DATABASE_URL` overrides
  `database.url`. When diarization is configured, the shared processing pipeline assigns
  speakers by overlapping transcript words with diarization turns.
- The S3 destination uses path-style requests and accepts a custom endpoint, so it works
  with MinIO and other S3-compatible services.
- `SAP_EMBEDDING_URL` or `embedding.url` enables speaker snippet embedding computation.
- `SAP_TTS_PRIMARY_URL`, `SAP_TTS_FALLBACK_URL`, and `SAP_TTS_DEFAULT_VOICE` configure
  streaming TTS.
- `SAP_ASR_PRIMARY_URL`, `SAP_ASR_TERTIARY_URL`, `SAP_ASR_PRIMARY_WEIGHT`,
  `SAP_ASR_TERTIARY_WEIGHT`, and `SAP_ASR_SECONDARY_WEIGHT` configure multi-model ROVER.
- `SAP_WAKE_BACKEND=text|acoustic` and `SAP_WAKE_MODEL_PATH` configure wake detection.
- `SAP_ASR_WINDOW_MS` bounds worker model request windows; model weights tune ROVER.
- `SAP_WORKER_QUEUES` selects queue partitions.
- `SAP_LLM_URL`, `SAP_LLM_MODEL`, `SAP_LLM_API_KEY`, and `SAP_LLM_SYSTEM_PROMPT` configure
  conversation replies.
- `SAP_WORKER_QUEUES` selects queue partitions (comma-separated).
- `SAP_RETENTION_SECONDS` enables periodic pruning of finished jobs, result transcript
  rows, and unreferenced audio objects older than the interval.
- Uploads select a destination with `POST /v1/audio?destination=archive`. Omission uses
  the default. The destination name and object key are stored with the audio metadata;
  workers resolve the same name from their own configuration.
- `SAP_MODEL_MANIFEST` points to a JSON manifest of on-device models, each file declaring an
  upstream URL and SHA-256. `SAP_MODEL_CACHE_DIR` (default system temp `sap-models`)
  stores verified downloads. The API serves the manifest at `GET /v1/models` and files at
  `GET /v1/models/{id}/files/{name}` with range and ETag support, so client pages do not
  need to allow upstream model hosts in CSP.
- Recording uploads and events live under `/v1/recordings`: create/list/get/delete,
  `/transcript`, `/transcript/revisions`, `/audio`, `/transcriptions`, `/events`,
  `/stream`, `/chunks`, and `/finalize`. Set `draft_hints: true` in a session/recording
  policy to allow bounded client draft text as best-effort final ASR hints.

Credentials currently live in the configuration file; protect its permissions. Secret
references through an external secret manager are future work.
