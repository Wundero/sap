# Unified platform configuration

`sap-server` reads environment variables and, when `SAP_CONFIG` points to a TOML file, that
file. Environment variables override file values.

```toml
[server]
bind = "0.0.0.0:8080"
roles = ["api", "live", "correction", "recordings"] # default all four; legacy "worker" = correction+recordings
shutdown_timeout_seconds = 25 # handler drain grace before workers release work

[database]
url = "postgres://sap:sap@postgres:5432/sap"

[embedding]
url = "http://diarization:8082" # optional; provides /embed and /diarize
# model = "3dspeaker-eres2net-base" # recorded with new speaker samples for re-embedding

[diarization]
backend = "http" # "http" (current service) or "speakrs"; see docs/diarization-backends.md
# url = "http://onnx-diarization:8082"
# model_dir = "/models/speakrs"
# execution_mode = "cpu" # cpu, cuda, cuda-fast, coreml, coreml-fast, migraphx
# max_chunk_seconds = 1800
# overlap_seconds = 10

[wake]
backend = "text" # or "acoustic" (requires build feature acoustic-wake and model_path)
# model_path = "/models/kws"

[agent]
llm_url = "http://llm:8000" # optional conversational replies
model = "default"
# api_key = "..."
system_prompt = "You are a concise, helpful voice assistant."

[retention]
seconds = 2592000 # recordings, transcripts, and finished jobs; 0 disables pruning
conversations_seconds = 0 # stopped conversations; 0 disables pruning
speech_requests_seconds = 0 # speech request rows; 0 disables pruning
speaker_samples_seconds = 0 # speaker samples; 0 disables pruning

[usage]
detail_retention_seconds = 2592000 # usage detail retention; 0/omitted keeps detail
rollup_retention_seconds = 31536000 # hourly/daily rollup retention; 0/omitted keeps rollups

[reporting]
dollars_enabled = true # false disables /v1/costs and recording cost; usage remains

[costs.aws]
region = "us-east-1"
purchase_type = "on_demand" # or "spot"
discount_percent = 0 # Savings Plans/EDP/private discount
# provider = "auto" # aws | other | none | auto

# Custom machine/group prices override AWS prices. Whole AWS instance prices
# split CPU/RAM at a comparable non-GPU rate and assign the rest to GPU.
[[costs.machines]]
match = "home-4090"
usd_per_vcpu_hour = 0.0
usd_per_gb_hour = 0.0
usd_per_gpu_hour = 0.35

[costs.storage.local]
usd_per_gb_month = 0.02

# Optional request, network, email, external-service and per-operation rates.
# [costs.requests]
# usd_per_write = 0.000005
# [costs.network]
# usd_per_gb_internet_out = 0.09
# [costs.email]
# usd_per_message = 0.0001
# [costs.external_services.llm]
# usd_per_token = 0.000002

[network]
region = "us-east-1" # deployment cloud region for network destination classification
same_region_hosts = ["storage.internal.example"] # hosts/suffixes treated as same region
# client_class = "internet" # client upload/download class; env SAP_CLIENT_NETWORK_CLASS
# SAP_NETWORK_REGION and SAP_NETWORK_SAME_REGION_HOSTS override the above.
# Audio destinations may set lifecycle_days to record the expected external
# lifecycle expiration used when correcting earlier external deletions.

[email]
# Email is off unless backend is explicitly set to "ses" or "smtp" (no fallback).
# backend = "ses" # or "smtp"
from_address = "sap@example.com"
# reply_to_address = "support@example.com"
# rate_limit_per_second = 1
# retention_days = 30
# brand_name = "SAP"
# brand_logo_url = "https://static.example.com/logo.svg"
# brand_primary_color = "#0f766e"
# brand_background_color = "#f8fafc"
# brand_text_color = "#111827"
# panel_url = "https://panel.example.com" # required for email links
# admin_url = "https://admin.example.com"
# support_url = "https://support.example.com"
# verification_ttl_seconds = 86400
# verification_resend_seconds = 300
# verification_resend_limit = 3
# address_hourly_limit = 5
# tenant_hourly_limit = 100
# admin_addresses = ["ops@example.com"]
# locale = "en"
# [email.ses]
# region = "us-east-1"
# configuration_set = "sap-email"
# notification_topic_arn = "arn:aws:sns:us-east-1:123456789012:sap-email-events"
# [email.smtp]
# host = "smtp.example.com"
# port = 587
# tls = "starttls" # starttls or implicit; plaintext rejected
# username = "sap"
# password_file = "/run/secrets/smtp-password" # never a literal password
# ca_file = "/etc/ssl/certs/private-smtp-ca.pem"

[audit]
retention_seconds = 189216000 # model and admin audit retention; default six years

[[audit.sinks]]
type = "webhook" # or cloudtrail_lake
name = "archive"
url = "https://audit.example.test/events"

[compliance]
default_level = "private" # local | private | baa | open; default open
loosest_level = "baa" # hard ceiling for any session, including overrides; default open
require_override_reason = true # require policy.compliance.reason when loosening above default

[settings]
# Keys or prefixes locked to this deployment file; runtime settings never override them.
locked = ["worker.qa_flag_threshold", "compliance"]

[logging]
filter = "info" # tracing EnvFilter directives; RUST_LOG is also supported
format = "text" # or "json"

[tts]
primary_url = "http://vllm-qwen3-tts:8000" # optional
fallback_url = "http://torch-chatterbox:8001" # optional
default_voice = "default"

# Optional: iroh clustering. Single-node deployments omit this table entirely.
[cluster]
# enabled = true # implied when any cluster setting is present; default false
topic = "sap"
seeds = ["<peer-endpoint-id>@10.0.0.11:4000"] # or just "<peer-endpoint-id>"
# discovery_dns = ["_sap._tcp.cluster.internal"] # stable name: TXT seeds and/or SRV targets
# allowed_peers = ["<peer-endpoint-id>"] # explicit allowlist
# secret = "shared-join-secret" # or SAP_CLUSTER_SECRET; needed with dynamic joins
# key = "<hex or base32 iroh secret key>" # stable node identity; generated if absent
relay = "default" # or "disabled" for private networks
# bind = "0.0.0.0:0"
# heartbeat_ms = 2000
# discovery_interval_ms = 30000
# peer_timeout_ms = 10000
# zone = "us-east-1a" # availability zone used to spread model replicas
# [cluster.model_copies."asr@1.0.0"] # or key by model id
# min = 1
# max = "all" # or a fixed number; "all"/"every_capable_node" for live models

[live]
# Live streaming models are configured separately from worker final-pass models.
max_sessions = 64 # per-process live WebSocket limit (SAP_LIVE_MAX_SESSIONS; 0 = unlimited)
fallback_url = "ws://onnx-parakeet:8084/stream" # multilingual streaming fallback
[live.fast_languages]
en = "ws://asr-live-fast-en:8080/stream"
# es = "ws://asr-live-fast-es:8080/stream"

[gpu_worker]
backend = "auto" # auto | cpu | cuda | vulkan | metal | rocm
# device = "cuda:0"
isolation = "shared" # shared one child for all models, or per_model
load_timeout_seconds = 300
transcribe_timeout_seconds = 120
max_consecutive_crashes = 3
max_clip_crashes = 2
restart_backoff_ms = 100
# gpu_memory_mb = 24576 # override detected GPU memory for startup fit checks

[recordings]
concurrency = 2 # recordings/final-pass workers (SAP_RECORDINGS_CONCURRENCY; fallback SAP_WORKER_CONCURRENCY)
queues = ["recordings", "live-final", "default"] # SAP_RECORDINGS_QUEUES

[correction]
concurrency = 1 # SAP_CORRECTION_CONCURRENCY (fallback SAP_ROLLING_CORRECTION_CONCURRENCY)
max_pending = 64 # skip new correction windows when this many are pending/leased (0 = unlimited)
max_age_ms = 30000 # skip correction windows older than this before calling the model (0 = no age limit)

[worker]
asr_url = "http://onnx-whisper:8081" # Whisper, weight 0.8
asr_tertiary_url = "http://onnx-parakeet:8084" # Parakeet, weight 1.0
asr_window_ms = 30000
asr_batch_size = 4 # max clips per model batch (SAP_ASR_BATCH_SIZE, 1..=64)
asr_batch_wait_ms = 20 # max wait to fill a batch (SAP_ASR_BATCH_WAIT_MS, <=10000)
asr_max_parallel_segments = 8 # in-flight segments per recording (SAP_ASR_MAX_PARALLEL_SEGMENTS)
qa_flag_threshold = 0.7 # default review threshold for agreement/confidence, 0..=1echo_max_delay_ms = 500 # max remote-to-local delay searched for echo
echo_max_level_db = -10.0 # echo must be at least this much quieter than remote
echo_max_residual_ratio = 0.25 # max local energy left unexplained by delayed remote audio
echo_min_envelope_correlation = 0.7 # min centered log-envelope correlation
echo_min_text_similarity = 0.8 # min token similarity to overlapping remote transcript
echo_text_window_ms = 1000 # timing slack for matching transcript text
filter_invented_text = true # remove prompt echoes and trailing subtitle credits from raw model output
rolling_correction_concurrency = 1
asr_primary_weight = 1.0
asr_secondary_weight = 0.8
asr_tertiary_weight = 1.0
diarization_url = "http://onnx-diarization:8082" # optional
concurrency = 2
queues = ["default", "premium"]

# Optional per-model single-model review calibration; unspecified fields inherit defaults.
[worker.confidence.models."qwen3-asr"]
threshold = 0.7
low_word_confidence = 0.6
low_language_confidence = 0.6
max_repetition_ratio = 0.35
min_chars_per_second = 0.5
max_chars_per_second = 25.0
word_confidence_available = true

[worker.confidence.models."whisper-large-v3"]
word_confidence_available = false # conservative disable; manifest capability also controls availability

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
# Static credentials are optional. Omit both to use AWS ambient credentials.
# access_key_id = "..."
# secret_access_key = "..."
# session_token = "..."

[speaker_sources]
default_cache_ttl_seconds = 7200 # fallback when Cache-Control is absent

[speaker_sources.sources.directory]
type = "api"
base_url = "https://snippets.example.com"
allowed_hosts = ["snippets.example.com"]
# token = "..."

[speaker_sources.sources.hr]
type = "postgres"
url = "postgres://readonly:password@db.example.com/hr"
table_name = "speaker_snippets"
user_id_column = "user_id"
audio_snippet_column = "audio"
```

- `roles` is any combination of `api`, `api-only`, `live`, `correction`, and
  `recordings`; omitted means all four roles (including live) in one process for local
  use. Legacy `worker` expands to `correction,recordings`, and legacy `api` still implies
  live processing; use `api-only` (or `api-only,live`) when splitting live onto its own
  machines so API pods do not transcribe. `api`/`api-only` and `live` serve HTTP/WebSocket
  endpoints so a split deployment can give live its own Service; live provisional
  transcription only runs when the `live` role is enabled. A local process can run
  everything; production can deploy each role on its own machines. GPU speech models (`backend = "transcribe_cpp"` in manifests) run
  in a child process started from the same `sap` binary as `sap gpu-child`; the worker
  parent never calls the C++ library. Child crashes are retried clip-by-clip (a clip that
  crashes twice fails without another retry), repeated crashes open a circuit breaker and
  mark the node unhealthy, and a timeout kills a hung child. `[gpu_worker]` configures the
  backend/device, `shared` or `per_model` isolation, timeouts, crash limits, and optional
  GPU-memory override; `SAP_GPU_BACKEND`, `SAP_GPU_DEVICE`, `SAP_GPU_ISOLATION`,
  `SAP_GPU_LOAD_TIMEOUT_SECONDS`, `SAP_GPU_TRANSCRIBE_TIMEOUT_SECONDS`,
  `SAP_GPU_MAX_CONSECUTIVE_CRASHES`, `SAP_GPU_MAX_CLIP_CRASHES`,
  `SAP_GPU_RESTART_BACKOFF_MS`, and `SAP_GPU_MEMORY_MB` override the matching file values.
- Builds containing `gpu-transcribe` include the `transcribe-cpp` engine and `sap
  gpu-child` mode. GPU release images are x86-only; CPU builds keep working without CUDA.
- `[models]` and `[pipeline]` replace the fixed three-slot ASR wiring with TOML model
  manifests (immutable version, checksum, capabilities, licence, backend). `backend =
  "native"` runs supported models in-process through Candle (`architecture = "whisper"`)
  or tinyasr (`architecture = "tinyasr"`); `SAP_CANDLE_DEVICE`,
  `SAP_CANDLE_CONCURRENCY`, `SAP_CANDLE_QUEUE_TIMEOUT_MS`, and `SAP_TINYASR_*` configure
  those tiers; see [candle-inference.md](candle-inference.md) and
  [tinyasr-backend.md](tinyasr-backend.md). `[models.s3]`
  supplies the bucket for direct weight downloads into `models.cache_dir`; selected
  manifests are validated when config loads, including commercial-use restrictions and
  backend stage compatibility. See [model-registry.md](model-registry.md) for the manifest
  schema, pipeline example, sub-stage diarization and reload/new-session semantics. Legacy
  `[worker]` ASR and diarization URL fields still work when `[pipeline]` is omitted.
- `[cluster]` is optional. With no cluster configuration the server runs standalone
  and never creates an iroh endpoint. Enabling clustering requires
  `allowed_peers`/`SAP_CLUSTER_ALLOWED_PEERS` or `secret`/`SAP_CLUSTER_SECRET` so
  unknown peers are rejected; the same secret/allowlist gates remote execution and gateway
  session forwarding. Stable discovery names resolve TXT seed entries (`node_id`,
  `node_id@host:port`, `node_id@ip:port`, `node_id@relay-url`) and SRV gateway targets
  (node id from a `<node_id>.host` label or target TXT record); removed records and
  left/expired nodes disappear without stale addresses. `SAP_CLUSTER_ENABLED`,
  `SAP_CLUSTER_TOPIC`, `SAP_CLUSTER_SEEDS`, `SAP_CLUSTER_DISCOVERY_DNS`,
  `SAP_CLUSTER_ALLOWED_PEERS`, `SAP_CLUSTER_SECRET`, `SAP_CLUSTER_KEY`,
  `SAP_CLUSTER_RELAY`, `SAP_CLUSTER_BIND`, `SAP_CLUSTER_HEARTBEAT_MS`,
  `SAP_CLUSTER_DISCOVERY_INTERVAL_MS`, `SAP_CLUSTER_PEER_TIMEOUT_MS`, and
  `SAP_CLUSTER_ZONE` override the matching file values. `[cluster.model_copies]` sets
  per-model minimum/maximum copies (`max = "all"`/`"every_capable_node"` for live).
  Nodes advertise hardware, loaded models, request load, zone, free slots per model/kind
  and replica policy, and compute deterministic placement and free-slot routing locally;
  gossip carries only placement/load, never jobs or sessions, and weights still download
  directly from S3. `GET /v1/cluster/metrics` (scope `metrics:read`) reports per-model
  copies, free slots, refused work, and moves. See [clustering.md](clustering.md).
- `SAP_CONFIG` selects the file. Without a file, the default is one local destination
  named `local` rooted at `SAP_AUDIO_DIR` (default `./data/audio`).
- `SAP_DEFAULT_DESTINATION` overrides `audio.default_destination` and requires that the
  name exists.
- `SAP_BIND`, `SAP_ROLES`, `SAP_WORKER_CONCURRENCY`, `SAP_WORKER_ID`, `SAP_ASR_URL`, and
  `SAP_DIARIZATION_URL` override the matching file values. `DATABASE_URL` overrides
  `database.url`. When diarization is configured, the shared processing pipeline assigns
  speakers by overlapping transcript words with diarization turns.
- The S3 destination uses path-style requests and accepts a custom endpoint, so it works
  with MinIO and other S3-compatible services. Static keys remain supported in TOML or
  via `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` (and optional `AWS_SESSION_TOKEN`).
- When `access_key_id` and `secret_access_key` are omitted, S3 uses the AWS ambient
  credential chain: static environment keys, EKS web identity (`AWS_WEB_IDENTITY_TOKEN_FILE`
  + `AWS_ROLE_ARN`) or Pod Identity (`AWS_CONTAINER_CREDENTIALS_FULL_URI` +
  `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE`), ECS task roles
  (`AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`), and EC2 instance roles. Temporary credentials
  are refreshed as they approach expiry, including across long multipart uploads, and
  signed GET URLs include the temporary session token. Set only one of `access_key_id` or
  `secret_access_key` and the destination fails configuration; `session_token` requires
  both static keys.
- `SAP_EMBEDDING_URL` or `embedding.url` enables speaker snippet embedding computation.
  `SAP_EMBEDDING_MODEL` or `embedding.model` records the model id on new samples and triggers
  background re-embedding of older samples from their retained audio when it changes.
- `SAP_DIARIZATION_BACKEND=http|speakrs` selects the diarization backend (also
  `diarization.backend`). `SAP_SPEAKRS_MODEL_DIR`, `SAP_SPEAKRS_MODE`,
  `SAP_DIARIZATION_MAX_CHUNK_SECONDS`, and `SAP_DIARIZATION_OVERLAP_SECONDS` configure the
  in-process speakrs backend. See [diarization-backends.md](diarization-backends.md).
- `SAP_TTS_PRIMARY_URL`, `SAP_TTS_FALLBACK_URL`, and `SAP_TTS_DEFAULT_VOICE` configure
  streaming TTS.
- `SAP_ASR_PRIMARY_URL`, `SAP_ASR_TERTIARY_URL`, `SAP_ASR_PRIMARY_WEIGHT`,
  `SAP_ASR_TERTIARY_WEIGHT`, and `SAP_ASR_SECONDARY_WEIGHT` configure multi-model ROVER.
  ROVER only merges hypotheses in the consensus detected language and skips or ignores
  models whose declared supported languages exclude it (Qwen3-ASR: 30 languages,
  Parakeet-TDT: 25 European languages, Whisper large-v3: 99 languages).
  `policy.align_words = false` disables optional forced word alignment per request; there
  is no legacy aligner URL switch. Manifest-based deployments configure
  `[[pipeline.alignment]]` (see [model-registry.md](model-registry.md)); concrete aligner
  adapters remain blocked on #141/#146.
- `SAP_WAKE_BACKEND=text|acoustic` and `SAP_WAKE_MODEL_PATH` configure wake detection.
- `SAP_ASR_WINDOW_MS` bounds the maximum transcription segment (default 30000 ms); without a caller language, speech detection chunks are 3–10 seconds and same-language transcript results are merged up to this bound. Model weights tune ROVER.
- `worker.asr_batch_size`/`SAP_ASR_BATCH_SIZE` (1..=64), `worker.asr_batch_wait_ms`/
  `SAP_ASR_BATCH_WAIT_MS` (0..=10000; 0 dispatches immediately), and
  `worker.asr_max_parallel_segments`/`SAP_ASR_MAX_PARALLEL_SEGMENTS` (1..=256) configure
  mixed-recording segment batching. Batches group by tenant/app isolation key, identical
  policy and similar length, rotate fairly across groups, adapt down on out-of-memory
  errors and recover after successful full batches, and keep queued audio and in-flight
  segment bytes bounded. The GPU supervisor splits child requests under the protocol
  frame cap. Keep GPU worker concurrency above 1 (Helm default 4) so concurrent
  recordings can share batches; Helm uses null checks so a configured `0` wait is kept.
- Loudness second-check thresholds default to Hex's starting points (`raised_floor_db = -45.0`,
  `margin_db = 4.0`, `min_run_ms = 300`, `loud_frame_share = 0.75`) and can be set with
  `SAP_SPEECH_SECOND_CHECK_RAISED_FLOOR_DB`, `SAP_SPEECH_SECOND_CHECK_MARGIN_DB`,
  `SAP_SPEECH_SECOND_CHECK_MIN_RUN_MS`, `SAP_SPEECH_SECOND_CHECK_LOUD_FRAME_SHARE` or
  `[worker.second_check]`. Values are validated; see [asr-pipeline.md](asr-pipeline.md).
- `SAP_QA_FLAG_THRESHOLD` or `worker.qa_flag_threshold` sets the default review threshold
  for agreement and single-model confidence flags (default `0.7`, range `0..=1`). A job,
  session, or recording `policy` may set `qa_flag_threshold` to override it for that
  request. `[worker.confidence.models."<model>"]` calibrates per-model single-model
  thresholds and signal limits (`threshold`, `low_word_confidence`,
  `low_language_confidence`, `max_repetition_ratio`, `min_chars_per_second`,
  `max_chars_per_second`, `word_confidence_available`); `threshold` defaults to the global
  review threshold. Multi-slot `[pipeline]` model builds receive the same calibration and
  threshold. Word-confidence availability comes from model manifest
  `capabilities.word_confidence` (or direct client model metadata), not the model name;
  unavailable confidence produces `confidence_score: null` and reason
  `unknown_word_confidence` without flagging on its own. Defaults are starting points and
  require corpus calibration; see [qa-calibration.md](qa-calibration.md).- `SAP_ECHO_MAX_DELAY_MS` (default `500`, max `5000`), `SAP_ECHO_MAX_LEVEL_DB` (default
  `-10`, range `-60..=0`), `SAP_ECHO_MAX_RESIDUAL_RATIO` (default `0.25`, range `0..=1`),
  `SAP_ECHO_MIN_ENVELOPE_CORRELATION` (default `0.7`, range `0..=1`),
  `SAP_ECHO_MIN_TEXT_SIMILARITY` (default `0.8`, range `0..=1`), and
  `SAP_ECHO_TEXT_WINDOW_MS` (default `1000`, max `10000`) or the matching
  `[worker].echo_*` fields tune conservative two-track echo detection. These defaults favour
  keeping words and are manually chosen, not fitted to a cloud dataset. See
  [transcripts.md](transcripts.md#two-track-echo-removal).
- `SAP_FILTER_INVENTED_TEXT` or `[worker].filter_invented_text` (default `true`) disables
  all invented model output filters when false, including prompt-echo, subtitle-credit,
  live, correction, and second-check filtering; see [asr-pipeline.md](asr-pipeline.md).
- `SAP_LIVE_FALLBACK_URL` (or `SAP_LIVE_MODEL_URL`) and `SAP_LIVE_FAST_LANGUAGES`
  (`en=ws://...,es=ws://...`) configure live streaming models independently of the worker
  ASR URLs. `[live]` / `[live.fast_languages]` provide the same file configuration.
  Sessions with no matching language use the multilingual fallback. When no live streaming
  model is configured, server-side live provisional transcription falls back to the legacy
  request/response path using `SAP_ASR_URL`, `SAP_ASR_PRIMARY_URL`, or
  `SAP_ASR_TERTIARY_URL` in that order.
- `onnx-parakeet` exposes `/stream` only when `PARAKEET_STREAM_MODEL_PATH` points at a
  streaming FastConformer-TDT model directory; `PARAKEET_STREAM_MODEL_TYPE` overrides the
  sherpa-onnx model type (default `nemo_transducer`).
- `SAP_WEIGHT_CACHE_DIR` overrides `models.cache_dir` for verified server model weight
  downloads; `SAP_COMMERCIAL_USE` (`1`/`0`/`true`/`false`/`yes`/`no`) overrides
  `models.commercial_use`.
- `SAP_CORRECTION_CONCURRENCY` (fallback `SAP_ROLLING_CORRECTION_CONCURRENCY` / alias
  `SAP_ROLLING_CORRECTION_MAX_CONCURRENCY`, or `correction.concurrency` /
  `worker.rolling_correction_concurrency`) caps concurrent rolling-correction workers;
  default 1. `SAP_CORRECTION_MAX_PENDING` (or `correction.max_pending`, default 64, 0 =
  unlimited) skips new windows once that many correction windows are pending/active for
  the same tenant+app, so one tenant's backlog cannot starve another, and
  `SAP_CORRECTION_MAX_AGE_MS` (or `correction.max_age_ms`, default 30000, 0 disables)
  skips too-late windows before decoding or calling the model. Corrections run in their
  own role pool and use the configured model pipeline, `SAP_ASR_PRIMARY_URL`, or the live
  transcriber.
- `SAP_RECORDINGS_CONCURRENCY` (fallback `SAP_WORKER_CONCURRENCY`) and
  `SAP_RECORDINGS_QUEUES` (fallback `SAP_WORKER_QUEUES`) configure the recordings worker
  role. Default queues are `recordings,live-final,default`; uploaded recordings use
  `recordings` priority 0 and the final pass after a live session uses `live-final`
  priority 2. Explicit `SAP_RECORDINGS_QUEUES`/`recordings.queues` are used as given;
  legacy `SAP_WORKER_QUEUES`/`worker.queues` are expanded to also include `recordings`
  and `live-final` so old queue overrides keep processing new work. Queue names must be
  1-64 characters from letters, digits, `.`, `_`, or `-`.
- `SAP_LIVE_MAX_SESSIONS` (or `[live] max_sessions`, default 64, 0 = unlimited) caps
  active live WebSocket sessions per process; over-limit creation/attach returns `503`
  with `live capacity is full` instead of slowing existing sessions. Sessions already
  streaming keep their permit until disconnect/finalize.
- `SAP_WORKER_QUEUES` selects legacy/recordings queue partitions; `SAP_RECORDINGS_QUEUES`
  takes precedence for the recordings role.
- `SAP_LLM_URL`, `SAP_LLM_MODEL`, `SAP_LLM_API_KEY`, and `SAP_LLM_SYSTEM_PROMPT` configure
  conversation replies.
- `SAP_WORKER_QUEUES` selects queue partitions (comma-separated).
- `SAP_SHUTDOWN_TIMEOUT_SECONDS` (or `server.shutdown_timeout_seconds`) sets the
  graceful-shutdown grace period, default 25 seconds. SIGTERM and Ctrl+C share the same
  path: `/ready` fails immediately, the API stops accepting connections and tells live
  WebSocket clients to reconnect, and workers stop claiming new work. In-flight jobs may
  finish until the deadline; work still running then is released back to the queue. The
  process allows an additional 5 seconds for releases and server shutdown to complete.
- `SAP_MIGRATE_ON_START=false` skips embedded schema migrations on server startup; use
  with `sap migrate` (or the Helm migration job) when a deployment applies migrations
  separately. Defaults to `true`. `sap migrate` connects with `DATABASE_URL`, applies
  embedded migrations, and exits; it is safe to run alongside other instances because
  `sqlx` serializes migrations with a Postgres advisory lock. See
  [platform-kubernetes.md](platform-kubernetes.md) for the Helm setup.
- `SAP_RETENTION_SECONDS` enables periodic pruning of finished jobs, result transcript
  rows, and unreferenced audio objects older than the interval.
- `SAP_MACHINE_ID` overrides the stable machine identifier (default
  `/etc/machine-id`, else hostname). `SAP_INSTANCE_TYPE` labels the instance type
  in machine heartbeats. `SAP_MACHINE_HEARTBEAT_SECONDS` (default `60`) and
  `SAP_MACHINE_METRICS_INTERVAL_SECONDS` control heartbeat/machine metric
  sampling; machine heartbeats persist hardware, GPUs, uptime and reconcile
  attributed plus idle time to uptime per machine and hour.
- `SAP_GPU_DEVICE_SHARE` (or `SAP_GPU_SHARE`) pins the GPU share claimed by one
  service (`0..=1`); when unset, services divide the device by the number of
  active compute processes reported by `nvidia-smi`. `SAP_MODEL_USES_GPU`
  overrides whether a Rust model service reports GPU execution; CPU-only hosts
  report zero GPU use. `SAP_USAGE_INTERVAL_SECONDS` (default `5`) controls
  streaming usage interval reports. Model memory estimates without a measurement
  use `SAP_MODEL_RAM_GB` and `SAP_MODEL_GPU_MEMORY_GB`.
- `[usage]` sets independent retention for durable usage detail records
  (`SAP_USAGE_DETAIL_RETENTION_SECONDS`) and hourly/daily usage rollups
  (`SAP_USAGE_ROLLUP_RETENTION_SECONDS`); `0` keeps that data. App-key requests can carry
  the optional `Sap-User-Reference` header to attribute usage to an app-scoped end user;
  delegated grants keep their existing `user_ref` binding.
- `[costs]` configures exact-decimal USD pricing (`SAP_COSTS_AWS_ENABLED`,
  `SAP_COSTS_PROVIDER`, `SAP_COSTS_AWS_REGION`, `SAP_COSTS_AWS_PURCHASE_TYPE`,
  `SAP_COSTS_AWS_DISCOUNT_PERCENT` override file values). The AWS client reads
  `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY` (optional `AWS_SESSION_TOKEN`) and
  needs read-only `pricing:GetProducts` and `ec2:DescribeSpotPriceHistory`.
  Fetched prices cache in Postgres and fall back to stale cache then documented
  fixtures during outages; unconfigured prices are `$0` marked unpriced. Tenant
  markup, price overrides, recalculation, exact-decimal policy, machine split,
  admin-only idle/overhead/email rules and the AWS bill comparison plan are in
  [costs.md](costs.md).
- `[reporting] dollars_enabled` (env `SAP_REPORTING_DOLLARS_ENABLED`, runtime setting
  `reporting.dollars_enabled`) turns tenant dollar reporting off while leaving
  `/v1/usage` available. Cost endpoints then return `403 dollar_amounts_disabled`.
  Public tenant reporting filters, groupings, cursors/CSV, finality/adjustments and
  privacy rules are in [tenant-reporting.md](tenant-reporting.md).
- `[compliance]` sets the deployment default level and hard ceiling. Sessions create,
  recordings, conversations and jobs accept an optional `policy.compliance` object
  (`level`, optional `zero_retention` and `allow_foreign_residency` qualifiers, and
  `reason`) or a shorthand level string; `POST /v1/audio` uploads always use the
  deployment default. Tightening from the default needs no
  special permission; loosening needs an app key with the `compliance:override` scope
  and a reason when `require_override_reason` is true. The effective values are stored
  in `policy.compliance` on the session/job and returned by `GET /v1/sessions/{id}`.
  `SAP_COMPLIANCE_DEFAULT_LEVEL`, `SAP_COMPLIANCE_LOOSEST_LEVEL` and
  `SAP_COMPLIANCE_REQUIRE_OVERRIDE_REASON` override the file values. A session with no
  permitted backend for a configured stage fails to start.
- `[audit]` configures the append-only model audit log. Records are written before
  audio processing, keyed-hashed for patient-data fields, hash-chained and
  verifiable with `sap audit verify`; lookups use `sap audit query` or
  `GET /v1/audit-records`. `retention_seconds` defaults to six years
  (`SAP_AUDIT_RETENTION_SECONDS`), prunes both model audit and admin audit rows, and
  also governs when retired model weights in the verified cache may be pruned.
  Outbox sinks (`cloudtrail_lake` or `webhook`) are delivered from Postgres after
  being written in the audit transaction. See [model-audit.md](model-audit.md).
- `[signup]` configures tenant sign-up mode (`invite` default, `approval`, `open`, `closed`), open-mode low starting limits, deployment cap, per-source/per-address/deployment hourly rate limits, invite lifetime, and the optional admin notification webhook. Environment overrides use `SAP_SIGNUP_*`. The same values are runtime settings under `signup.*`. See [signup.md](signup.md).
- `[email]` configures outbox-backed email delivery; it is off until `backend` is
  explicitly `ses` or `smtp`, with no automatic fallback. SES v2 uses the AWS SDK
  standard credential chain (ECS task role, EKS workload identity, EC2 instance
  role, or local profile) and `email.ses.region`/`configuration_set`/
  `notification_topic_arn`. SMTP requires STARTTLS or implicit TLS and a password
  from `SAP_SMTP_PASSWORD`, `SAP_SMTP_PASSWORD_FILE`, or
  `SAP_SMTP_PASSWORD_COMMAND`; file/command secrets are re-read each send for
  rotation without downtime. `SAP_EMAIL_ENCRYPTION_KEY` (64 hex characters) encrypts
  addresses at rest and `SAP_EMAIL_RETENTION_DAYS` controls retention. Fixed message
  templates, per-deployment branding/links, tenant contacts and preferences, verification
  tokens, unsubscribe links, panel send limits, and `sap email preview` are documented in
  [email.md](email.md), along with the minimal SES send policy, bounce/complaint
  verification, Compose Mailpit catcher, admin stats scopes, and `sap email test`.
- Retention is configurable per data class in runtime settings and TOML without
  named compliance presets: `retention.seconds` (recordings, transcripts, finished
  jobs), `retention.conversations_seconds`, `retention.speech_requests_seconds`,
  `retention.speaker_samples_seconds`, `retention.usage_detail_seconds`,
  `retention.usage_rollup_seconds`, and `audit.retention_seconds`. Environment
  fallbacks are `SAP_RETENTION_SECONDS`,
  `SAP_RETENTION_CONVERSATIONS_SECONDS`,
  `SAP_RETENTION_SPEECH_REQUESTS_SECONDS`,
  `SAP_RETENTION_SPEAKER_SAMPLES_SECONDS`,
  `SAP_USAGE_DETAIL_RETENTION_SECONDS`,
  `SAP_USAGE_ROLLUP_RETENTION_SECONDS`, and `SAP_AUDIT_RETENTION_SECONDS`.
  A tenant may override content and usage retention through the admin tenant
  settings `retention` object (`recordings`, `conversations`,
  `speech_requests`, `speaker_samples`, `usage_detail`, `usage_rollup`); unset
  classes inherit the deployment policy. Audit retention is deployment-wide
  because the model audit hash chain spans tenants. The deployment file can lock
  `retention` or `audit` paths like any other runtime setting. Deletes managed by
  sap are authoritative: privacy deletion ignores content retention, while billing,
  usage, and audit retention still applies. External storage lifecycle deletions
  already recorded by storage metering keep their earlier actual deletion time and
  costing corrections, and missing objects are reported unavailable instead of
  integrity errors. See [privacy.md](privacy.md).
- A single-tenant deployment can meet HIPAA-style controls using existing
  settings: run one tenant, set `[compliance]` `default_level = "baa"` and
  `loosest_level = "baa"` with a strict override reason policy, keep local or
  contracted no-foreign-residency model backends, configure short content
  retention plus audit retention, set `SAP_AUDIT_HASH_KEY`, enable database and
  bucket encryption at rest/in transit, and configure destination lifecycle rules.
  sap records those expectations but does not itself certify HIPAA compliance.
- `SAP_LOG_FILTER` (or standard `RUST_LOG`) configures tracing filters, for example
  `info,sap_server=debug`. `SAP_LOG_FORMAT=text|json` selects text or JSON log output.
  The model services use the same environment variables; `SAP_LOG_FILTER` takes
  precedence over `RUST_LOG`.
- Uploads select a destination with `POST /v1/audio?destination=archive`. Omission uses
  the default. The destination name and object key are stored with the audio metadata;
  workers resolve the same name from their own configuration.
- `[speaker_sources.sources.<name>]` defines named external API (`type = "api"`) and
  Postgres (`type = "postgres"`) speaker sources. Credentials, URLs, table and column
  names stay in this file; jobs reference only the source name and user ids. Each source
  may declare a `[compliance]` profile and is checked against session compliance rules.
  `POST /v1/admin/apps/{app_id}/speaker-sources` allows a source for an app. See
  [speaker-snippets.md](speaker-snippets.md).
- `SAP_MODEL_MANIFEST` points to a JSON manifest of on-device models, each file declaring an
  immutable upstream URL, size, and SHA-256. Models can also declare `license` and
  `attribution` metadata; a ready-to-use pinned manifest ships at
  `config/on-device-models.json` (Cactus Whistle, Moonshine Tiny/Small Streaming, Parakeet v3).
  `SAP_MODEL_CACHE_DIR` (default system temp `sap-models`) stores verified downloads. The API
  serves the manifest at `GET /v1/models` and files at `GET /v1/models/{id}/files/{name}` with
  range and ETag support, so client pages do not need to allow upstream model hosts in CSP.
- Recording uploads and events live under `/v1/recordings`: create/list/get/delete,
  `/transcript`, `/transcript/revisions`, `/audio`, `/transcriptions`, `/events`,
  `/stream`, `/chunks`, and `/finalize`. Set `draft_hints: true` in a session/recording
  policy to allow bounded client draft text as best-effort final ASR hints. Policies also
  accept `prompt` (up to 512 characters) and `keyterms` (plain strings or `{ "keys": [...] }`
  groups, up to 128 entries, 128 characters per spelling, 2048 characters total) for
  vocabulary biasing on Qwen3-ASR, GPU-fork Whisper, and GPU-fork Parakeet; unsupported
  models (including Cohere 2, ONNX HTTP sidecars, native Candle Whisper, and stateful
  live streaming; windowed live sessions use the configured model path) are reported in
  transcript `warnings`. Parakeet applies terms against the
  audio and uses sounds-like replacements only from `find_replace` rules with
  `replace: true` that map a spelling to a configured keyterm; `replace: false` rules stay
  annotation-only. Policies also accept `find_replace` rules (`{key, value, replace, keys?}`,
  up to 128 rules, 128 characters per key or alternate spelling, 128 alternates per rule,
  512 characters per value, 2048 characters total) and premade `mode` names
  (`pharmaceutical`, `legal`) that bundle prompt, keyterms, and replacements.


## Runtime settings

TOML remains the starting point and works without Postgres overrides. When `[settings] locked`
lists a key or prefix (for example `worker.qa_flag_threshold` or `compliance`), the file value
wins and admin API changes to that setting are rejected as locked. Runtime-adjustable keys are
the pipeline model slots, shadow/alignment models, review threshold and confidence calibration,
transcription window, concurrency, echo and second-check thresholds, invented-text filtering,
content retention, audit retention, compliance default/ceiling/reason policy, deployment
default tenant limits, and tenant sign-up settings (`signup.*`). File/environment-only values are never accepted by runtime settings:
database and listen addresses, authentication/OIDC, encryption keys, storage credentials,
external API keys, cluster join secrets/keys, SMTP credentials, and audit sink secrets. Unknown
or secret-looking keys are rejected.

Every change is stored in Postgres as an immutable, complete, numbered settings version with the
author (reported `X-Sap-Actor` when present), required reason, complete before/after documents,
validation result, and optional `restored_from` version. Admin endpoints under
`/v1/admin/settings` provide:

- `GET /v1/admin/settings` — current effective document, version, and locked paths.
- `POST /v1/admin/settings/preview` — merge a partial update, validate it, and list changed keys
  and dangerous-change flags without saving.
- `POST /v1/admin/settings` — validate, save, and apply a complete next version. The body carries
  `expected_version`; a stale value returns `409 conflict` instead of overwriting another edit.
- `POST /v1/admin/settings/restore/{version}` — restore an earlier version as a new immutable
  version while preserving current deployment locks.
- `GET /v1/admin/settings/history` and `/history/{version}` — immutable version visibility.
- `GET /v1/admin/settings/export` — current effective settings rendered as TOML.
- `GET /v1/admin/settings/status` — applied version, per-node status, and apply alerts.

Validation applies the existing pipeline, licence, compliance, retention, and model evaluation
gate rules. Pipeline changes are validated against refreshed manifests and every newly selected
model binding needs a passing evaluation gate record (`sap eval --record --manifest <file>`);
`POST /v1/admin/settings` can never promote an ungated model. Invalid or incompatible versions
are rejected before saving. A node that cannot validate or apply a version keeps its last good
version, records an alert, logs the failure, and reports the error in `/v1/admin/settings/status`.

Propagation is bounded at **10 seconds** (`PROPAGATION_BOUND_SECONDS = 10`): API and worker
processes poll Postgres every 5 seconds and apply the newest version atomically. Every API
response includes `X-Sap-Settings-Version`, and admin status reports each node's applied version.
Processes identify themselves with `SAP_NODE_ID` (default: API process id or worker id). Live
sessions keep the pipeline snapshot they captured at start; new sessions/jobs use the applied
version, and each session/job policy, transcript response, and model audit record includes
`settings_version`.

Admin scopes are additive: normal runtime settings changes use the `settings` scope (or legacy
unscoped sysadmin/`full`). Loosening compliance defaults/ceilings/reason policy or shortening
audit retention needs the stronger `full` admin scope plus a non-empty reason. `POST
/v1/admin/credentials` still requires `full` (or legacy unscoped) and cannot be reached with
`settings`, so a settings credential cannot create a `full` credential.

Per-tenant overrides use `GET|PUT|DELETE /v1/admin/tenants/{tenant_id}/settings`. Supported
fields are `limits` (known quota dimensions, `-1` unlimited; applied to tenant-scope quota
policies), `spend_reset_period` (`daily`, `weekly`, `monthly`, or `yearly`), `markup_bps`
(`0..=100000`), `compliance_level` (bounded by the deployment ceiling; loosening above the
deployment default requires `full` and a reason), and `allowed_models` (unique safe model ids or
`id@version`, checked against the model registry when a pipeline is configured; non-empty lists
restrict pipeline model selection for that tenant). Spend reset period and markup are stored and
validated here for the spend-limit and pricing slices to consume when those features land.

## Authentication and application ownership

- `GET /health` is the liveness probe and stays `200 ok`. `GET /ready` is the readiness
  probe; it returns `200 ready` normally, `503 draining` as soon as shutdown starts, and
  `503 gpu worker unhealthy` when the GPU child circuit breaker is open. `GET /metrics`
  (public, no bearer token) exposes Prometheus metrics including `sap_gpu_healthy`,
  `sap_gpu_model_ready{model,version,precision,backend}`, crash/restart counters, request
  batch counters (`sap_gpu_batch_requests_total`, `sap_gpu_clips_total`,
  `sap_gpu_batch_max_clips`), and the last measured child restart duration. Set
  `SAP_HEALTH_BIND` (or
  `server.health_bind`) on worker-only processes to expose the same `/health`, `/ready`,
  and `/metrics` endpoints without the API role.
- `SAP_AUTH_MODE` defaults to `api_key`; every `/v1/*` route except `/health`,
  `/ready`, and `/metrics` requires an `Authorization: Bearer` credential. `/metrics` is
  public like the probes (it exposes per-model names/versions/precision, restart/crash
  counters, and request counts), so restrict it with network policy/ingress if that
  metadata must not be exposed. `disabled` is accepted only with
  `SAP_ALLOW_INSECURE_LOCAL=1` and a loopback `SAP_BIND`.
- Create the first sysadmin credential once with `SAP_BOOTSTRAP_CONFIRM=1
  DATABASE_URL=... sap bootstrap-sysadmin`. It prints the key once and stores only a hash.
  See [platform-deployment.md](platform-deployment.md#first-time-credential-setup) for the
  container bootstrap and app/worker key setup flow.
- Use the sysadmin API to manage tenants (lifecycle and limits), apps, API keys, quota
  policies, allowed upload destinations, speaker sources, OIDC mappings, worker credentials,
  and scoped admin credentials. `POST /v1/admin/credentials` creates a distinct panel
  credential with `read_only`, `billing`, `tenants`, `settings`, or `full` scope; existing
  unscoped sysadmin keys keep full access. Send `X-Sap-Actor` with the signed-in person's
  identifier to record both credential and reported actor in admin audit entries. Admin
  reads for `admin_audit` and `model_audit` are at `GET /v1/admin/audit` and
  `GET /v1/admin/model-audit`. Admin operations reads cover jobs, queues, workers, models,
  versions, evaluation/shadow results and cluster state; model promotion, rollback and
  evaluation recording require the `settings` scope, enforce the evaluation gate and
  licence/compliance validation, and audit before/after values.
- Admin reporting endpoints `GET /v1/admin/usage`, `GET /v1/admin/costs`,
  `GET /v1/admin/costs/machines`, `GET /v1/admin/costs/overhead` and
  `GET /v1/admin/performance` require `billing`, `read_only`, `full` or an existing
  unscoped sysadmin key. Usage and cost reports filter by time, tenant, app, internal
  user id, recording, model, machine and resource type, group by one or more dimensions
  with hourly/daily/monthly steps, paginate with stable keyset cursors and export CSV.
  Responses report raw cost, markup and tenant price separately, split idle and
  overhead by cause (including in grand totals), return IDs only, and carry
  estimated/unpriced/settling indicators. Performance reads durable Postgres minute
  summaries across replicas and combines histogram buckets before computing percentiles.
- Set `SAP_ADMIN_BIND` (or `[server] admin_bind`) to serve admin routes, `/admin/docs`, and
  `/openapi/admin.json` on a separate private listener; the main listener then serves only
  public/app routes. Leaving it unset keeps admin routes on the main listener.
- App resources are isolated by tenant and app; resource routes require the caller's app
  ownership and scopes. The typed admin client is generated separately from the public SDK
  in `packages/sap-admin-sdk` from `openapi/admin.json`.
- OIDC requires `SAP_OIDC_ISSUER`, `SAP_OIDC_AUDIENCE`, and `SAP_OIDC_JWKS_URL`.
  `SAP_OIDC_JWKS_TTL_SECONDS` defaults to 300. Subjects must be bound to an existing app
  principal before a token is accepted.
- A worker role requires `SAP_WORKER_KEY` to be an active worker credential.
- Webhook destinations require a 64-character hexadecimal AES-256 key. Configure exactly one source: `SAP_WEBHOOK_ENCRYPTION_KEY`, `SAP_WEBHOOK_ENCRYPTION_KEY_FILE` (a mounted secret file), or `SAP_WEBHOOK_ENCRYPTION_KEY_COMMAND` (a command whose stdout is the key). The command option lets a deployment fetch from a secret manager with its workload identity, for example `aws secretsmanager get-secret-value --secret-id sap/webhook-key --query SecretString --output text` or `aws ssm get-parameter --name /sap/webhook-key --with-decryption --query Parameter.Value --output text`. The command runs through the shell and is trusted deployment configuration. The API encrypts signing secrets at rest and workers need the same key to sign deliveries. Deployments without a key can still use every other API but cannot create or deliver webhooks or store/replay credential-bearing idempotent responses; non-secret idempotent responses remain available in plaintext.
- Set `SAP_WEBHOOK_REQUIRE_DNS_CHALLENGE=true` to require a TXT record at `_sap-verification.<destination-host>.` in addition to the signed HTTP challenge. The verify endpoint returns the exact record name and value. Without the setting, the DNS value is still returned but is not required.
- Failed authentication is limited per source and presented credential to 20 attempts per fixed UTC minute; the server must receive client addresses via the listener connect-info (enabled in the normal binary).
- Model services must be reachable only on a trusted internal network. Do not publish
  their ports publicly; use network policy or a gateway that authenticates service calls. Set the same
  non-empty `SAP_INTERNAL_TOKEN` on SAP and every model service to require and send a
  shared bearer token; unset keeps local development and tests open. `/health`, `/ready`,
  and `/metrics` stay open.
- Include a `grant` object (`user_ref`, optional `role`, `scopes`, and `ttl_seconds`) when
  creating a recording, conversation, speaker, or TTS request to receive a resource-bound
  `sapg_` credential. Re-mint with `POST /v1/recordings/{id}/grants` or
  `POST /v1/conversations/{id}/grants` and revoke with `DELETE /v1/grants/{id}` (requires
  `grants:manage`). TTS requests can be pre-created at `POST /v1/tts/requests` and streamed
  at `POST /v1/tts/requests/{id}/stream`. App credentials mint short-lived `sapt_`
  recording capabilities with `POST /v1/live-tickets` for one operation (`upload`,
  `download`, `stream`, or `events`) and the bound app user. Browser HTTP uploads and
  downloads use `Authorization: Bearer`, with download always requiring a separate
  capability. Browser WebSockets open without credentials in the URL and authenticate
  with a single-use per-socket first JSON message, then receive a hashed rotating `sapr_`
  reconnect token bound to the exact session and operation. Non-browser WebSocket clients
  may use the `Authorization` header. Direct-user credentials work only on their bound
  resource and cannot list, delete, or manage resources. The SDK `RecordingObserver` mints
  an events ticket per connection and reuses its reconnect token, and
  `createProxyAssetResolver` accepts a `CredentialProvider` or injected headers.
- Sysadmins set durable limits with `POST /v1/admin/quotas` using
  `{tenant_id, app_id?, user_ref?, dimension, limit_value}`. `limit_value: -1` is
  unlimited. `requests_per_minute` is enforced as a fixed UTC-minute window on every
  authenticated app/grant/capability request and authenticated handshake; `uploaded_bytes_month`
  is reserved before audio, chunk, and speaker sample storage (settled to actual stored
  size for `/v1/audio`), `tts_characters_month` before synthesis starts (including
  conversation turns and sockets), and `ws_connections` while a recording, session, or
  conversation socket is open. `concurrent_jobs` and `concurrent_live_sessions` persist for
  the job/session lifetime, including jobs created internally by session assembly and
  transcription retries and user scope from inline grants; stopping a conversation closes
  its session and releases its reservation. `processed_audio_seconds_month` is reserved
  before worker model work and settled once in the successful completion transaction,
  `llm_tokens_month` reserves an input estimate before provider calls and settles actual
  input+output estimate, and `stored_bytes` is enforced transactionally by database
  triggers over both audio objects and staged session chunks with tenant, app, and user
  scopes. Reservations that are not settled are released after their expiry by the
  periodic reconciler.

API keys, grants, capability tickets, reconnect tokens, and OIDC mappings are stored hashed/durably in Postgres rather
than in the configuration file. Protect process environment and config file permissions for
secrets supplied at startup; external secret-manager references are future work. See
[auth-and-quotas.md](auth-and-quotas.md) for the explicit deferred-items list (OAuth token
issuance, WebSocket message-rate limits, connection rate limits, and model circuit
breakers).
