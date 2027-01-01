# Diarization backends

Diarization runs behind the `DiarizationBackend` trait in `sap-processing`. A backend
returns speaker turns plus reusable per-speaker embeddings (`DiarizationOutput`), and can
also extract one embedding for speaker enrollment. `BackendDiarizer` and
`BackendEmbedder` adapt a backend to the existing processing pipeline and speaker-sample
interfaces.

## Backends

| Backend | Selection | Status |
|---|---|---|
| `http` | Platform config default; `services/onnx-diarization` with `DIARIZATION_BACKEND=sherpa` default | Current production path (sherpa-onnx + 3D-Speaker) |
| `speakrs` | `DIARIZATION_BACKEND=speakrs` in the service, or `[diarization] backend = "speakrs"` in `sap-server` | Implemented and opt-in; default switch pending the measured comparison below |
| DiariZen | Not implemented | Deferred: released model weights are CC BY-NC 4.0 |

`services/onnx-diarization` exposes both backends over the same `/diarize` and `/embed`
protocol, so the evaluation runner can compare them with the existing HTTP diarization
client. The default remains `sherpa` until the comparison on the labelled corpus passes.

### Platform configuration

```toml
[diarization]
backend = "speakrs" # or "http" (default)
# HTTP backend (also accepts worker.diarization_url / SAP_DIARIZATION_URL)
# url = "http://onnx-diarization:8082"
# speakrs backend
model_dir = "/models/speakrs"
execution_mode = "cpu" # cpu, cuda, cuda-fast, coreml, coreml-fast, migraphx
max_chunk_seconds = 1800 # default 30 minutes; bounds memory for 2-3 hour recordings
overlap_seconds = 10
ahc_threshold = 0.6
cross_chunk_threshold = 0.6

[embedding]
url = "http://onnx-diarization:8082" # optional; when unset and diarization uses speakrs, speakrs embeddings are used
model = "3dspeaker-eres2net-base" # optional model id recorded with new speaker samples
```

Environment overrides: `SAP_DIARIZATION_BACKEND`, `SAP_DIARIZATION_URL`,
`SAP_SPEAKRS_MODEL_DIR`, `SAP_SPEAKRS_MODE`, `SAP_DIARIZATION_MAX_CHUNK_SECONDS`,
`SAP_DIARIZATION_OVERLAP_SECONDS`, `SAP_DIARIZATION_AHC_THRESHOLD`,
`SAP_DIARIZATION_CROSS_CHUNK_THRESHOLD`, `SAP_EMBEDDING_MODEL`.

### Service configuration

Fetch the speakrs CPU model bundle into `docker/models/speakrs` with `scripts/fetch-models.sh`
(or mount another directory):

```bash
DIARIZATION_BACKEND=speakrs \
SPEAKRS_MODEL_DIR=/models/speakrs \
SPEAKRS_MODE=cuda `# cuda on the RTX 4090; cpu is the default` \
PORT=8083 onnx-diarization
```

`SPEAKRS_MAX_CHUNK_SECONDS` and `SPEAKRS_OVERLAP_SECONDS` tune chunking. The
`SPEAKRS_MODEL_DIR` bundle is pinned by `scripts/fetch-models.sh` to
`avencera/speakrs-models` revision `67f963b6a1d94fcd4678948237b3cc8bd69bf1d8`.

For the default sherpa backend, `DIARIZATION_NUM_THREADS` sets the ONNX Runtime thread
count for both segmentation and speaker embeddings (default: available CPU parallelism;
must be a positive integer). The service runs sherpa inference on Tokio's blocking pool
rather than blocking the async runtime. Requests constrained to exactly one speaker
(`X-Min-Speakers: 1` and `X-Max-Speakers: 1`) return a single full-duration speaker turn
without loading or running segmentation/embedding models.

## speakrs behavior

- **Speaker bounds:** `min_speakers` and `max_speakers` from the processing policy are
  enforced. When a run finds fewer than the minimum, AHC threshold retries lower the
  threshold up to three times and keep the result with the most speakers; a recording
  with no evidence for the requested minimum cannot invent speakers. When a run finds more
  than the maximum, the closest speaker centroids are merged until the count reaches the
  maximum.
- **Reusable embeddings:** every `speakrs` result includes L2-normalised speaker centroids
  from `DiarizationResult::speaker_centroids()`. `ProcessingPipeline` returns them to the
  worker, which matches them directly with `match_speaker_embeddings` when the embedder's
  model id matches (no clip re-embedding); otherwise it falls back to `match_speakers`.
  `SpeakrsDiarizationBackend::embed` uses the same WeSpeaker model for enrollment samples
  and cluster matching. Its model id is `speakrs-0.8.1/wespeaker-voxceleb-resnet34`.
- **Long recordings:** audio is chunked into 30-minute windows with 10-second right context
  by default. Speaker labels are reconciled across chunks by cosine similarity of chunk
  centroids, turns are clipped to each chunk's core interval, and touching turns merge.
  This keeps a single speakrs pipeline run bounded instead of feeding a 2-3 hour file to
  one run. Decoding currently materialises the full 16 kHz mono PCM buffer (about 690 MiB
  for three hours) before chunking; the per-chunk inference memory is bounded.
- **Formats:** input is decoded by the shared `decode_pcm16k` path (Symphonia/Opus with an
  ffmpeg fallback), so non-WAV recordings are handled.

### Embedding model changes

`speaker_samples.embedding_model` records the model that produced each stored embedding
(migration `0031_speaker_embedding_model.sql`; existing rows are `legacy`). Speaker
matching only loads samples whose `embedding_model` equals the configured embedder's
`model_id()`, so legacy or differently modeled vectors are never compared against new
queries. `sap-server` runs `reembedding::reembed_stale_samples` at startup and every six
hours: samples whose recorded model differs from the configured embedder's `model_id()`
are re-embedded from their retained audio object and updated with the new model id.
When no embedding URL is configured and diarization is HTTP, no embedder is exposed:
samples return the documented `503` and speaker matching is skipped. HTTP embedder
deployments set `embedding.model` / `SAP_EMBEDDING_MODEL` when the external embedding
model changes; speakrs uses the built-in constant.

## Comparing DER with the current service (#43)

The comparison uses the #43 `sap-asr-eval` diarization run and report path on the same
labelled audio. A local smoke run exercised the full path with real speakrs CPU weights
and the sherpa-onnx service on synthetic two-voice audio; that smoke result is not a
held-out corpus measurement and is not committed as a baseline. The measured comparison
on the acquired `corpus-v1` labelled data remains pending the corpus and service runs,
so the defaults stay `http`/`sherpa`.

1. Start the current sherpa-onnx service on port 8082 (default `DIARIZATION_BACKEND=sherpa`)
   and the speakrs service on port 8083 with `DIARIZATION_BACKEND=speakrs`,
   `SPEAKRS_MODEL_DIR=/models/speakrs`, and `SPEAKRS_MODE=cuda`.
2. Run both diarizers over the same corpus with the #43 tooling:

   ```bash
   cargo build -p sap-asr-eval
   target/debug/sap-asr-eval run \
     --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
     --models eval/models.diarization.json --task diarization \
     --output /srv/sap-eval/runs/diarization-comparison.json \
     --hardware "NVIDIA RTX 4090 24GB, driver <version>, CUDA <version>"

   target/debug/sap-asr-eval report \
     --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
     --run /srv/sap-eval/runs/diarization-comparison.json \
     --split test --json > /srv/sap-eval/runs/diarization-comparison-report.json

   python3 eval/tools/compare_diarization.py \
     --report /srv/sap-eval/runs/diarization-comparison-report.json \
     --baseline sherpa-onnx --candidate speakrs --max-regression 0.0
   ```

`eval/models.diarization.json` names both services. The report includes per-group DER
(`error_rate`, miss, false alarm, and confusion time) and latency for each diarizer on the
identical items; `compare_diarization.py` exits non-zero on a missing item or any group
whose DER regresses beyond `--max-regression` and prints `switch_recommended`. The results
are also usable with `eval/tools/aggregate_baseline.py`.

Decision gate: keep `sherpa`/`http` as the default unless `switch_recommended` is true on
the held-out test split (and the long `long-en-over-1h`/`long-en-over-2h` items complete).
After a passing measured run is recorded, change the defaults in
`services/sap/src/config.rs` and `services/onnx-diarization/src/main.rs` to `speakrs` and
record the baseline with model versions and hardware.

## Licence review

- `speakrs` 0.8.1 crate: Apache-2.0.
- `avencera/speakrs-models` used by speakrs: conversions of
  `pyannote/segmentation-3.0` (MIT, CNRS), `pyannote/wespeaker-voxceleb-resnet34-LM`
  (CC BY 4.0), and `pyannote/speaker-diarization-community-1` PLDA/VBx parameters
  (CC BY 4.0). Commercial use is allowed with attribution/notice retention.
- **DiariZen:** the code is MIT but all published pretrained weights are CC BY-NC 4.0
  because training included RAMC, MSDWild, and DIHARD-3 (and share-alike meeting data).
  It is therefore not added unless commercially usable weights with compatible training
  data are released.
