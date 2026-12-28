# Long-session E2E and model-service CI (PR #85, issue #29)

- **Model-service CI is a separate path-filtered workflow**: `.github/workflows/model-services.yml`
  runs `cargo test -p onnx-whisper -p onnx-parakeet -p onnx-diarization` only when those
  service paths, their shared crates (`sap-processing`, `sap-audio`, `sap-domain`),
  dependency lockfiles/toolchain, or the workflow change. The unconditional `cargo check`
  step was removed from the platform job. It restores the arch-scoped shared Cargo cache,
  saves it on `main` (the platform job runs on x64 and this job on arm64, so their cache
  keys do not collide), and cancels superseded runs per ref.
- **Long-session path regression coverage**: `assign_speakers` preserving utterance
  `words` for a single diarization speaker was already fixed on the updated base branch
  (issue #23's word-separator preservation); this PR adds
  `single_speaker_split_preserves_utterance_words` as a regression test rather than a
  new fix. The scenario also found `rover_vote` returning an error when every successful
  ASR hypothesis for a silent window had no words, which would fail `MultiModelTranscriber`
  jobs on long silent stretches. All-empty hypotheses now produce an empty final
  transcript while a completely empty hypothesis list still errors; language selection
  uses the weighted vote over non-empty hypotheses and falls back to all hypotheses only
  when every one is empty.
- **Fake models are served by real handlers**: `sap-e2e` implements deterministic engines
  against `onnx-whisper::handler::AsrEngine`, `onnx-parakeet::handler::AsrEngine`, and
  `onnx-diarization::handler::{Diarizer, SpeakerEmbedder}`, then mounts the real handlers on
  loopback. `onnx-parakeet` gained a library target so its handler can be used outside the
  binary, matching `onnx-whisper`. This links the sherpa-onnx shared libraries even without
  model weights or a GPU.
- **Separate local crate keeps platform CI light and ignored**: `crates/sap-e2e` is a
  workspace member but is not in any CI package list; its long-session tests are
  `#[ignore]`d. It runs the full path through the public API and worker loops against a
  disposable Postgres database, uses `ffmpeg`/libopus to generate the one-hour two-speaker
  WebM/Opus fixture, and checks the assembled bytes, the trailing short window, long
  silence gaps, and matched speaker external IDs. A debug run takes about three minutes,
  mostly Opus decode/resample.
- **Fixture speakers need a gap**: contiguous turns at different frequencies were merged
  by the fake detector into one segment; the schedule leaves a short silence between
  speakers, matching realistic turn gaps. The RTX 4090 real-weight procedure is documented
  in `docs/long-session-e2e.md`, and the compose `asr` profile now includes
  `onnx-diarization` on loopback port 8082.
- **Mixed-model ROVER timestamps**: a 2-hour RTX 4090 run with Qwen3-ASR (no token
  timestamps, distributed word times) and Parakeet (token timestamps) produced
  out-of-order final word times because ROVER picked each slot's representative
  independently. `rover_vote` now advances output word times monotonically while keeping
  slot order. The rerun passed structural checks (ordered timestamps inside the decoded
  duration), matched both enrolled speakers, and verified exact assembled WebM bytes in
  373 s.
- **Scenario cleanup and validation**: the scenario validates/builds the transcriber
  before mutating the test database, and aborts its server/workers plus removes its temp
  directory and best-effort deletes created entities on both success and error paths.
- **Browser fallback timeout root cause**: concurrent HTTP fallback chunks can complete
  out of order, and the client's per-channel ack watermark was overwritten instead of
  advanced monotonically (`pruneChunks(3)` followed by stale `pruneChunks(2)` lowered
  `highestAckedSequence`). The uploader then saw empty pending chunks but a watermark
  below its last sequence and looped forever. Every store backend and `DeliveryManager`
  now keep the maximum acked watermark; the Playwright fallback test also injects an
  immediately failing WebSocket instead of relying on a loopback TCP timeout.
