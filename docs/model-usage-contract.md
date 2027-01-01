# Model-service usage contract (v1)

Status: **implemented**. Contract version: **1** (see
`docs/model-usage-contract.json` for the machine-readable field list).

Every bundled model service (Rust and Python) and every in-process model path
reports measured resource use through this contract. Third-party model services
can implement the same contract.

## Response envelope

- Successful non-streaming JSON responses include a `usage` object with the
  fields below and the response header `x-sap-usage-contract: 1`.
- Failed model responses return a JSON object with `error` and `usage` (for
  example `{"error":"model failed","usage":{...}}`) and the same contract
  header. Failures still report the resources consumed before failing.
- A streaming call reports incremental usage at intervals (default 5 seconds,
  configured by `SAP_USAGE_INTERVAL_SECONDS`) and a final report covering the
  remaining interval:
  - WebSocket JSON protocols send `{"type":"usage","usage":{...}}`.
  - Binary HTTP audio streams (speech synthesis) opt in with
    `x-sap-usage-stream: 1`; the response becomes `application/x-ndjson` with
    `{"type":"audio","data":"<base64>"}` chunks and `{"type":"usage","usage":{...}}`
    events. Without the opt-in header the binary audio response is unchanged.
- In-process models produce the identical `usage` object through
  `sap_telemetry::usage::UsageTracker` and emit it on the measurement seam.

## Usage object

All quantities are non-negative. Missing GPU hardware reports `gpu_seconds: 0`,
`gpu_memory_gb_seconds: 0`, `gpu_device_count: 0` and quality `measured`; it
is not an estimate. A CPU-only model on a GPU host reports zero GPU time. When a
service cannot measure a quantity it returns an estimate and lists the field as
`"estimated"` in `qualities`. Consumers mark missing reports as estimates too.

| Field | Meaning |
|---|---|
| `contract_version` | `1` |
| `operation` | Catalog operation: `transcribe`, `diarize`, `embed`, `synthesize`, `chat` |
| `model`, `model_version` | Model identity |
| `outcome`, `error_type` | `succeeded`/`failed` and low-cardinality error class |
| `audio_seconds`, `tokens` | Input/output work size |
| `batch_size`, `batch_basis`, `batch_share` | Concurrent requests sharing the execution and this request's weighted share (`audio_seconds`, `tokens`, `characters` or `requests`) |
| `queue_seconds` | Time waiting for a permit or inference lock; excluded from GPU execution and CPU time |
| `gpu_seconds` | GPU execution seconds attributed to this request: time-sliced across overlapping batches by `batch_basis`, multiplied by `gpu_device_share` |
| `gpu_memory_gb_seconds` | GPU memory held over execution; loaded model GPU memory is divided among active requests |
| `cpu_seconds` | CPU time actually used by the request (thread CPU time), not elapsed time |
| `ram_gb_seconds` | RAM held over execution; loaded model RAM is divided among active requests |
| `machine_seconds` | Fractional machine occupancy attributed to the request for idle/uptime reconciliation |
| `gpu_device_count` | GPUs on the machine (zero on CPU-only hosts) |
| `gpu_device_share` | Fraction of the shared GPU claimed by this service process (`SAP_GPU_DEVICE_SHARE` override or `1 / active processes` on the busiest shared device) |
| `model_ram_gb`, `model_gpu_memory_gb` | Loaded model memory held (shared among active requests; idle is tracked separately by the tracker) |
| `ram_gb`, `gpu_memory_gb` | Current process RAM / GPU memory |
| `qualities` | Per-dimension `measured` or `estimated` |
| `streaming` | `{sequence, since_seconds, final_report}` for incremental streaming reports |
| `request_id` | Optional stable service request identifier |

## Shared GPU and accounting rules

- Several services sharing one GPU each report `gpu_device_share` (for example
  two services both loaded on the RTX 4090 report `0.5`), so their combined
  attributed GPU time does not exceed device time. `SAP_GPU_DEVICE_SHARE` pins
  the share for deployments where process detection is unavailable.
- Execution intervals are distributed over all requests active in that interval
  weighted by audio length, tokens or characters; queue wait is never included.
- Loaded model memory is shared by active requests and idle model memory is
  accounted separately (`UsageTracker::idle_snapshot` / machine idle
  reconciliation).
- CPU time is measured with `/proc/thread-self/stat` (Rust) or
  `time.thread_time()` / `time.process_time()` (Python), not wall time.

## Persisting into the ledger

The server parses `usage` on every model response (including failures and
streaming intervals) and emits a `MeasurementEvent`. The ledger measurement sink
attaches tenant, app, user, job, stage, machine and attempt attribution from the
active task scope and appends idempotent `usage_records` rows for the computer
resource dimensions (`gpu_seconds`, `gpu_memory_gb_seconds`, `cpu_seconds`,
`ram_gb_seconds`, `machine_seconds`). Audio/characters/tokens remain owned by
the operation-specific ledger writes so they are never double counted.
