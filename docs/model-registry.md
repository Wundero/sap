# Model registry and validated pipelines

Server-side processing stages are selected from one TOML manifest per immutable model
version and a declarative `[pipeline]` configuration. Pipelines are validated when config
loads; nothing about a model selection is discovered mid-session.

## Manifest format

Each `.toml` file describes one model id and immutable version:

```toml
schema = 1
id = "qwen3-asr"
version = "1.0.0"
name = "Qwen3-ASR 1.7B"
architecture = "qwen3_asr"
precision = "q4_k_m" # quantization/precision label recorded in audit entries
backend = "sidecar" # native | onnx | sidecar | transcribe_cpp | vendor
protocol = "qwen_chat" # sidecar only: qwen_chat | onnx_asr | onnx_diarization
# memory_mb = 4096 # optional cluster placement runtime RAM requirement
# gpu_memory_mb = 8192 # optional accelerator requirement; absent/0 means CPU-capable

[capabilities]
stages = ["asr"] # asr, diarization, segmentation, speaker_embedding, clustering, alignment
languages = ["en", "fr", "es"]
streaming = false
word_timestamps = true
language_detection = true
source_url = false
word_confidence = true # true only when this backend/runtime returns calibrated token confidence

[license]
spdx = "Apache-2.0"
url = "https://example.test/licence"
attribution = "Example attribution"
commercial_use = "allowed" # allowed | not_allowed

[compliance]
level = "private" # local | private | baa | open
zero_retention = true # promise not to retain input/output beyond the request
foreign_residency = false # true if data may leave the local jurisdiction

[weights]
uri = "s3://sap-models/qwen3-asr/1.0.0/model.tar"
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
size_bytes = 123456789
# filename = "model.tar" # optional; defaults to the final URI path segment
```

- Optional `memory_mb` / `gpu_memory_mb` fields declare runtime host and accelerator
  memory requirements for cluster placement. Without `memory_mb`, placement estimates
  runtime host memory from the weight artifact size with runtime overhead; without
  `gpu_memory_mb`, a model is CPU-capable unless the node explicitly targets a GPU device.
- `precision` records the quantization/precision actually deployed (for example
  `bf16`, `f16`, `q8_0`, `q4_k_m`). It is included in model audit parameters; manifests
  without it remain valid for existing backends.
- `backend = "transcribe_cpp"` selects the crash-isolated shared GPU worker. These
  manifests must declare `precision`, `gpu_memory_mb > 0`, and a `.gguf` weight filename;
  weights are still pinned by the manifest SHA-256 and cached by the existing verifier.
  `config/models/` has a ready-made Qwen3-ASR manifest.
  The loaded model architecture (`Model::arch()` from the GGUF, not the manifest label)
  selects how clips are batched: `qwen3_asr`, `parakeet`, `granite_speech`, `voxtral`,
  `canary` and `moonshine` use the full batched path; `cohere_asr`/`cohere_v2` and
  `whisper` batch the decoder while running the encoder per utterance/clip; unknown
  architectures run clips serially in the child. Truncated/repetition-stopped decodes keep
  their partial transcript plus warning in both single and batch paths instead of failing
  the job. Configure all
  models hosted on one machine in that machine's pipeline. At worker
  startup SAP checks the summed `gpu_memory_mb` against detected GPU memory (or
  `[gpu_worker] gpu_memory_mb` / `SAP_GPU_MEMORY_MB`) and refuses to start with the model
  list and required/available MiB when they do not fit.
- Checksums are 64 hexadecimal SHA-256 characters. A manifest missing a checksum,
  capability stage, licence, or safe weight path fails validation. `capabilities.source_url`
  is descriptive metadata for discovery/audit; the server's pipeline stages currently
  ignore it and decide direct-source support from the stage implementation.
  `capabilities.word_confidence` controls single-model review confidence for this exact
  model version/runtime: set it true only when the configured backend emits calibrated
  token confidence (for example Qwen on vLLM log-probabilities), and false when the
  runtime reports placeholders (sherpa-onnx Whisper). The same model id can differ by
  runtime, so #146 shared GPU `transcribe-cpp` manifests must declare the capability for
  that runtime rather than inheriting assumptions from another server.
- Republishing an existing `id` + `version` with different content is rejected; publish a
  new version instead. Model ids are unique within a registry snapshot.
- `commercial_use = "not_allowed"` models can be catalogued, but a pipeline that selects
  them is rejected while the deployment has commercial use enabled (the default). The
  error names the model, version, and licence and says what to do.
- `[compliance]` declares how a backend may handle audio, hints, transcripts,
  embeddings, rescorers and shadow models. Omitted fields default conservatively:
  in-process `native`/`onnx` backends are `local` with zero retention and no foreign
  residency; `sidecar`/`vendor` backends default to `open` with no zero-retention or
  residency promise, so an operator must state `level = "private"` plus
  `zero_retention = true` and `foreign_residency = false` to make a self-hosted sidecar
  usable by a `private` session.

## Weights from S3

Configure the bucket once:

```toml
[models]
manifest_dir = "models"
cache_dir = "/var/lib/sap/models"
# commercial_use = true # default; set SAP_COMMERCIAL_USE or models.commercial_use=false for non-commercial deployments

[models.s3]
endpoint = "https://s3.us-east-1.amazonaws.com"
bucket = "sap-models"
region = "us-east-1"
access_key_id = "..."
secret_access_key = "..."
# session_token = "..."
```

When a pipeline loads, every referenced weight object is fetched directly from S3,
streamed to a temporary file, checked against the declared size and SHA-256, and only then
renamed into the cache under `<id>/<version>/<sha256>/<filename>`. A mismatch deletes the
temporary download and refuses to start the pipeline. Cached weights are reused across
restarts. `SAP_WEIGHT_CACHE_DIR` overrides `models.cache_dir` (the separate client model
proxy cache uses `SAP_MODEL_CACHE_DIR`); `SAP_COMMERCIAL_USE` accepts
`1`/`0`/`true`/`false`/`yes`/`no`. Relative manifest paths and `models.cache_dir` resolve
against the directory containing the `SAP_CONFIG` file.

## Pipeline configuration

Add a `[pipeline]` table to `SAP_CONFIG`:

```toml
[pipeline]
asr = [
  { model = "qwen3-asr", weight = 1.0 }, # backend = "transcribe_cpp"
  { model = "parakeet-tdt-v3", weight = 1.0, url = "http://onnx-parakeet:8084" },
]

[gpu_worker]
backend = "cuda"
device = "cuda:0" # optional exact device selector
isolation = "shared" # shared (one child for all models) or per_model
transcribe_timeout_seconds = 120
max_consecutive_crashes = 3
max_clip_crashes = 2
restart_backoff_ms = 100
# gpu_memory_mb = 24576 # optional override for startup fit validation

# Either one combined diarization model:
[pipeline.diarization]
model = "pyannote-v3"
url = "http://onnx-diarization:8082"

# Or explicit diarization sub-stages (requires registered non-sidecar backends;
# the built-in sidecar adapter only serves whole asr/diarization stages):
# [pipeline.diarization]
# segmentation = { model = "pyannote-seg" }
# embedding = { model = "pyannote-embed" }
# clustering = { model = "ahc" }

# Optional shadow evaluation models (audited, compliance-checked, never affect output):
# shadow = [{ model = "parakeet-tdt-v3", weight = 1.0, url = "http://onnx-parakeet:8084", share = 0.25 }]

# Optional forced word alignment stages. Multiple entries are tried in order and the
# first whose manifest declares the utterance language is used. Concrete aligner
# backends are not built in on this branch; they require shared worker support (#141/#146).
# [[pipeline.alignment]]
# model = "alignment-model"
```

At load, SAP checks that:

- at least one ASR model is listed, ids are known, weights are finite and positive, and no
  ASR id is repeated;
- every model declares the capability stage it is filling;
- diarization sets either one combined model or all three sub-stages, never both;
- the selected backend is registered in this build and can serve that stage (for sidecar
  models this includes a valid HTTP(S) URL and a compatible wire protocol);
- selected licences permit this deployment's commercial-use setting;
- each optional `[[pipeline.alignment]]` model declares the `alignment` stage and a
  registered backend factory that can build it. Alignment is optional and dropped by
  compliance filtering when a session forbids its manifest profile; permitted aligners are
  included in weight preparation and model audit records (`purpose = "alignment"`). No
  built-in sidecar/native aligner adapter exists yet; concrete adapters are blocked on
  #141/#146 shared worker support.

The first ASR slot is also used alone for live previews; the remaining ASR models
participate in worker chunk transcription and ROVER voting. The legacy `[worker]` ASR URL
fields remain supported when `[pipeline]` is omitted.

## Stage and backend contracts

- `AsrStage` sits on the shared `Transcriber` contract plus a `StageIdentity` model
  binding. `AlignerStage` / `Aligner` is the cross-model forced alignment contract
  (`align(audio, language, text) -> timed units`), with `AlignerRouter` routing by declared
  language support and bounding concurrent calls; `AlignedTranscriber` applies results and
  keeps estimated timings on failure. Concrete adapters (for example Qwen or Cohere Nano)
  are not included on this branch.
- `DiarizationStage` sits on `Diarizer`; a diarization pipeline may also be composed from
  `SegmentationStage`, `SpeakerEmbeddingStage`, and `ClusteringStage`.
- `native`, `onnx`, `sidecar`, `transcribe_cpp`, and `vendor` are `BackendKind` values
  created through the common `BackendFactory` trait. The built-in server supplies the
  `sidecar` adapter, the in-process Candle `native` adapter (`architecture = "whisper"`,
  `stages = ["asr"]` with a tarred weight artifact or unpacked directory; see
  [candle-inference.md](candle-inference.md)), the in-process tinyasr `native` adapter
  (`architecture = "tinyasr"`, `stages = ["asr"]`; see
  [tinyasr-backend.md](tinyasr-backend.md)), and `transcribe_cpp` hosted by the shared
  GPU child supervisor (`sap gpu-child`). Native stages run inference off the async
  reactor under bounded concurrency (`SAP_CANDLE_CONCURRENCY`,
  `SAP_CANDLE_QUEUE_TIMEOUT_MS`, `SAP_TINYASR_CONCURRENCY`,
  `SAP_TINYASR_QUEUE_TIMEOUT_MS`) and map model/panic failures to transcription errors;
  an API-only process keeps live connections up if a model pipeline fails to load, while
  worker and combined API+worker processes fail fast at startup. Other runtimes register
  factories behind the same stage traits without changing pipeline or server code.

## Compliance enforcement

The deployment config sets `[compliance]` `default_level` and `loosest_level` (see
[platform-configuration.md](platform-configuration.md)). Each session may tighten from
the default; requesting a looser level or qualifier requires the `compliance:override`
permission and, when configured, a non-empty reason. The effective policy is stored in
the session/job policy under `policy.compliance` and is copied to all jobs derived from
that session.

When a session starts or a worker resolves a pipeline, models whose `level` is looser
than the session or whose retention/residency qualifiers conflict are excluded. Multiple
ASR slots may be filtered down to the permitted subset, but if an ASR or diarization
stage has no permitted backend the pipeline fails to start or the job fails instead of
dropping that stage. Legacy HTTP `[worker]` transcription and `embedding.url` endpoints
have no manifest metadata and are treated as `open`/retained/foreign-residency, so strict
sessions reject them rather than contacting an unknown third party.

## Model audit trail

Every session, recording, conversation and job records the models that will handle
it before audio is processed, including shadow models and mid-session snapshot
changes. Records are append-only, hash-chained (`sap audit verify`), keyed-hashed
for patient-data fields, and exported through a transactional outbox. See
[model-audit.md](model-audit.md).

## Manifest changes and sessions

The active pipeline is an immutable snapshot of validated model bindings. The runtime
watches manifest contents and rebuilds a new snapshot on change. Live sessions capture
their snapshot when they start and workers resolve a snapshot per job, so a manifest edit
or promotion/rollback only affects later sessions/jobs. Editing an existing version in
place is refused and the last valid snapshot stays active.

## Promotion, rollback, shadow mode, and retired weights

Use `sap models promote --manifest <candidate.toml> --manifest-dir <dir>` and
`sap models rollback --model <id> --manifest-dir <dir>`, or the admin API
`POST /v1/admin/models/{model_id}/promote` and
`POST /v1/admin/models/{model_id}/rollback`, to switch the active manifest for new
sessions while recording manifest history in Postgres. Admin promotion validates the
manifest against the configured pipeline and deployment licence policy and requires a
passing evaluation gate result for the exact version and checksum. Shadow slots support a
`share` in `0.0..=1.0` (default `1.0`) selecting a deterministic share of sessions; they
run after primary output is committed and never affect it. Retired weights stay cached
and are pruned only after the audit retention period. See
[model-evaluation.md](model-evaluation.md).
