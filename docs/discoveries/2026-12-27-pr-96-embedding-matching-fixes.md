# Discoveries — PR #96: Embedding matching fixes and local speakrs verification

- **HTTP diarization without an embedding URL must not expose an embedder**: an
  `HttpDiarizationBackend` exposes `embed()` only when it was built with an HTTP embedder.
  `DiarizationBackend::supports_embeddings()` now gates the `BackendEmbedder` fallback in
  `sap-server`, so HTTP diarization without `SAP_EMBEDDING_URL` leaves `embedder = None`:
  transcriptions skip speaker matching, sample uploads return the documented `503`, and
  the re-embedding task does not start. Covered by a `sap-server` bin test and a snippet
  API test.
- **Precomputed speakrs centroids reach the worker**: `Diarizer::diarize_output` and
  `Transcriber::transcribe_output` carry `DiarizationOutput` (turns plus per-speaker
  embeddings and their model id) through `ProcessingPipeline`, persisting it in the
  resumable diarization stage with backward compatibility for legacy turn arrays. The
  worker uses `match_speaker_embeddings` directly when the diarization embedding model
  matches the configured embedder; otherwise it keeps the clip re-embedding fallback.
- **Stale-model samples were matchable during re-embedding**: `list_speakers_with_embeddings`
  now takes the current model id and filters stored samples by `embedding_model`, and the
  worker passes `embedder.model_id()`. Store and worker tests cover mixed old/new samples.
- **Migration collision from base merge**: base added `0028_processing_stage_results.sql`;
  this PR's migration was renumbered to `0029_speaker_embedding_model.sql`.
- **speakrs backend identity for resumable stages**: `BackendDiarizer::model_identity`
  now delegates to the backend's configuration identity instead of a generic adapter type
  name, so switching HTTP URLs or speakrs chunk/threshold/mode settings invalidates cached
  diarization stage results.
- **Real speakrs runtime verification (local, not a corpus baseline)**: with the pinned
  model bundle (`67f963b6a1d94fcd4678948237b3cc8bd69bf1d8`) and `SPEAKRS_MODE=cpu` on the
  RTX 4090 host, the `onnx-diarization` service loaded models, served `/diarize` and
  `/embed` (WeSpeaker 256-dim vector), and completed a 40s two-voice espeak-ng clip in
  about 2m17s CPU (~3.4x audio duration; CUDA was not compiled/run in this check). The
  #43 `sap-asr-eval run --task diarization` + `report` + `compare_diarization.py` path ran
  against both real services on that synthetic clip and produced a measured comparison
  (sherpa-onnx DER 18.60%, speakrs DER 50.11% on the synthetic TTS voices, so
  `switch_recommended=False`). That clip is synthetic and does not meet the issue #49 gate
  for acquired `corpus-v1` labelled audio, so defaults remain `http`/`sherpa`.
- **Remaining blocker**: the held-out `corpus-v1` acquisition/labels and a CUDA build/run
  are still required before switching defaults; the 2–3 hour end-to-end corpus item path
  was not run on this host. Real multi-chunk inference is exercised with a 72s clip and a
  30s `SPEAKRS_MAX_CHUNK_SECONDS` setting.
