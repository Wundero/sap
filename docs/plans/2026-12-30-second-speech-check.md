# Second speech check for audio earshot misses (#176)

**Goal:** When earshot finds no speech, run a loudness-based second check over a raised steady background, transcribe kept audio as uncertain, drop stock-phrase hallucinations only for second-check-only audio, and report skipped time and check disagreements.

**Architecture:** `sap-audio::loudness` estimates the quietest-window floor (100 ms windows of 20 ms frames), requires a raised floor (`-45 dBFS` default), finds 300 ms runs at least 4 dB above it with 75% of frames loud, and returns speech segments. `ChunkedTranscriber` runs earshot as before; only when earshot emits no speech does it reuse streamed loudness levels to find second-check segments, re-decode to extract bounded chunks, transcribe them, mark utterances with `UncertainSpeechDetection`, suppress stock phrases only for those chunks, and record `skipped_audio_ms`, `speech_disagreements`, and `second_check_model_ms` on the transcript. Live non-streaming sessions call the same shared loudness/earshot helper; streaming sessions already send all audio to the model. Thresholds live in `LoudnessConfig` and are configurable via server TOML/env. Disagreement flags flow into #135 review flags and review-report threshold handling.

## Constraints

- Work only in `/home/sam/repos/sap/worktrees/issue/176-second-speech-check`.
- Existing transcripts/constructors must deserialize and compile; new fields default empty/zero/None.
- Keep recording memory bounded (no second full decoded copy); only frame levels (one float per 20 ms) are retained.
- No cloud/model weights/datasets; real tuning and measurements are manual.
- TDD: write failing tests before implementation; fmt, tests, clippy `-D warnings` on touched packages.

## Tasks

1. **Audio loudness detector** (`crates/sap-audio/src/loudness.rs`)
   - Tests: steady noise alone, speech a few dB over fan, dense key clicks, quiet-room knock, short reply, streaming matches batch, configurable threshold.
   - Implement `LoudnessConfig`, `LoudnessSpeechDetector`, `StreamingLoudnessDetector`.
2. **Domain result metadata** (`crates/sap-domain/src/transcript.rs`)
   - Tests: legacy defaults, new `FlagReason` round-trip, disagreement range round-trip.
   - Add `skipped_audio_ms`, `speech_disagreements` (`SpeechDisagreementRange`), `second_check_model_ms`, `FlagReason::UncertainSpeechDetection`.
3. **Processing integration** (`crates/sap-processing/src/lib.rs`, new `speech_check.rs`, `qa.rs`, `rover.rs` review preservation, `pipeline.rs`)
   - Tests: quiet/noisy second-check speech transcribed + flagged uncertain; steady noise/typing/knocks only not transcribed; stock phrase dropped only on second-check-only audio; earshot speech unchanged (including "Thank you."); short yes/no kept; skipped total + disagreement ranges reported; thresholds configurable; review flags preserve detection uncertainty; extra model time measured.
   - Implement shared PCM helper, stock phrase list, bounded second-check extraction, pipeline options.
4. **Server config + live wiring** (`services/sap/src/config.rs`, `model_pipeline.rs`, `main.rs`, `session.rs`, `api.rs`)
   - Tests: config parsing/validation, live non-streaming silence skipped and second-check marked, streaming unchanged.
   - Wire `LoudnessConfig` into pipeline builds and `AppState`; shared check in live non-streaming branch.
5. **API/SDK/docs** (`services/sap/src/openapi.rs`, SDK packages, docs)
   - Update OpenAPI components, regenerate SDKs, update hand-written TS types/tests, document in `docs/asr-pipeline.md`, `docs/transcripts.md`, `docs/platform-configuration.md`, discovery file.
6. **Verification**: targeted tests, clippy, fmt, SDK tests/typecheck/lint, commit, push, PR to `issue/136-word-timings`.
