# PR #97 merge with diarization backends and eval gate

- **Config keeps both QA threshold and diarization backend**: `Config::load` now parses
  `qa_flag_threshold` alongside the newer `diarization` backend selection (HTTP or
  speakrs), retaining the old `SAP_DIARIZATION_URL` fallback for HTTP/ONNX/Sherpa modes.
- **New fixture compatibility**: eval gate fixtures needed `qa_utterances`; the speaker
  match test needed QA utterance defaults; and `sap-e2e`'s fake diarizer needed the new
  `sample_rate` argument and `audit` AppState field.
