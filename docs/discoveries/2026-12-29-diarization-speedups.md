# Discoveries — diarization service speedups

- **Sherpa was single-threaded by default**: `sherpa-onnx` 2.0.4 defaults
  `OfflineSpeakerSegmentationModelConfig.num_threads` and
  `SpeakerEmbeddingExtractorConfig.num_threads` to 1, and the service never overrode them.
  The service now resolves `DIARIZATION_NUM_THREADS` (default: available CPU parallelism)
  and applies it to both segmentation and embedding models, including `/embed`.
- **Blocking worker moved off Tokio**: `SherpaDiarizer::diarize` ran synchronous ONNX work
  directly on the async runtime thread. The handler now moves owned decoded samples into
  `spawn_blocking` and runs the diarizer there, avoiding a runtime stall and allowing
  concurrent requests to use separate blocking threads.
- **Known single-speaker short-circuit**: when the policy bounds are exactly
  `min_speakers = max_speakers = 1`, the service returns one `speaker_00` turn covering
  the decoded audio without invoking the diarization model; `/embed` remains available for
  speaker matching.
- **Compose and docs**: `docker/platform-compose.yml` forwards
  `DIARIZATION_NUM_THREADS`; `docs/diarization-backends.md` documents the thread setting,
  blocking-pool execution, and single-speaker shortcut.
