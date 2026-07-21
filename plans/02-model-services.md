# Phase 02: Model-Serving Services

**Goal**: Stand up all 4 model-serving services with thin HTTP APIs, independently verifiable before any queueing exists.

**Dependencies**: Phase 01 (monorepo structure, shared crates, Docker infra)

## Detailed Tasks

### Task 1: asr-primary (Python/vLLM — Qwen3-ASR 1.7B)
- **WHERE**: `services/asr-primary/Dockerfile`, `services/asr-primary/requirements.txt`, `services/asr-primary/serve.py`, `services/asr-primary/README.md`
- **HOW**:
  - `serve.py`: FastAPI (or simple Flask) server wrapping vLLM. Load model from `/models/qwen3-asr-1.7b/`. Endpoint `POST /v1/chat/completions` (OpenAI-compatible) with proper audio message format for Qwen3-ASR. Enable `logprobs=true` to get per-token confidence. Health endpoint `GET /health`.
  - `requirements.txt`: `vllm>=0.6`, `fastapi`, `uvicorn`, `torch`, `transformers`
  - `Dockerfile`: Multi-stage. FROM nvidia/cuda:12.4-runtime-ubuntu22.04. COPY requirements.txt and install. COPY serve.py. ENV MODEL_PATH=/models/qwen3-asr-1.7b. CMD uvicorn serve:app --host 0.0.0.0 --port 8000. COPY docker/models/qwen3-asr-1.7b/ into /models/. Mount GPU via nvidia-container-runtime. Healthcheck: curl localhost:8000/health.
  - `README.md`: Document expected API contract: POST body shape, response shape with logprobs, environment variables, GPU requirements.
  - NOT a Cargo/bun member — excluded from workspace.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `docker build -t sap-asr-primary services/asr-primary/`; `docker run --gpus all -p 8000:8000 sap-asr-primary`; `curl -X POST localhost:8000/v1/chat/completions -H "Content-Type: application/json" -d '{...}'` returns transcript with logprobs

### Task 2: asr-secondary (Rust/sherpa-onnx — Whisper large-v3 ONNX)
- **WHERE**: `services/asr-secondary/Cargo.toml`, `services/asr-secondary/src/main.rs`, `services/asr-secondary/src/handler.rs`, `services/asr-secondary/Dockerfile`, `services/asr-secondary/package.json`
- **HOW**:
  - `Cargo.toml`: Binary crate. Dependencies: axum, serde+serde_json, sherpa-onnx (with whisper feature), tokio, tracing, anyhow, sap-core (for config types). Workspace dependency refs.
  - `main.rs`: Axum server. Load OfflineRecognizer with Whisper large-v3 config from ONNX files at configurable path (env `WHISPER_MODEL_PATH` default `/models/whisper-large-v3`). Route `POST /asr` accepting raw audio bytes + optional `language` hint in headers. Route `GET /health` returning 200.
  - `handler.rs`: `async fn transcribe(audio: Bytes, language: Option<String>) -> Json<WhisperResult>` — call `recognizer.create_stream()`, feed audio samples, collect result. Return `{ text: String, tokens: [{ text, confidence, start, end }], language: String }`.
  - `Dockerfile`: Multi-stage. Builder: rust:latest + cargo chef. Runtime: debian:bookworm-slim. COPY models from docker/models/whisper-large-v3. Healthcheck.
  - `package.json`: Standard turborepo wrapper (like Phase 01 Task 8).
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p asr-secondary` (handler unit test with fixture WAV audio bytes + expected result); `cargo build -p asr-secondary`; `docker build`; `curl -X POST localhost:8080/asr --data-binary @test.wav -H "X-Language: en"`

### Task 3: asr-tertiary (Rust/sherpa-onnx — Parakeet-TDT ONNX)
- **WHERE**: `services/asr-tertiary/Cargo.toml`, `services/asr-tertiary/src/main.rs`, `services/asr-tertiary/src/handler.rs`, `services/asr-tertiary/Dockerfile`, `services/asr-tertiary/package.json`
- **HOW**:
  - Same pattern as asr-secondary but using `OfflineTransducerModelConfig` (sherpa-onnx Parakeet-TDT). Model path from `/models/parakeet-tdt/`.
  - Endpoint `POST /asr` with same contract (raw bytes + language hint).
  - Return format identical to secondary for uniform consumer code.
  - Note: CC-BY-4.0 license.
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p asr-tertiary`; `cargo build`; `docker build`; `curl` test

### Task 4: diarization (Rust/sherpa-onnx — Speaker Diarization)
- **WHERE**: `services/diarization/Cargo.toml`, `services/diarization/src/main.rs`, `services/diarization/src/handler.rs`, `services/diarization/Dockerfile`, `services/diarization/package.json`
- **HOW**:
  - `main.rs`: Axum server. Load `OfflineSpeakerDiarization` with pyannote segmentation model + 3D-Speaker embedding model from configurable paths (`/models/pyannote-segmentation`, `/models/3dspeaker-embedding`).
  - `handler.rs`: `POST /diarize` accepts raw audio bytes + optional `X-Num-Speakers` header. Calls `diarizer.process(audio_samples, sample_rate)` → returns `{ turns: [{ start: f64, end: f64, speaker: String }] }`. If `num_speakers` provided, pass to clustering config to suppress over/under-clustering.
  - Health endpoint `GET /health`.
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p diarization` (handler test with known speaker-turn audio fixture); `docker build`; `curl` with 4-speaker sample → ~4 clusters

### Task 5: scripts/fetch-models.sh — Model download & bake process
- **WHERE**: `scripts/fetch-models.sh`, `docker/models/.gitignore`
- **HOW**:
  - `fetch-models.sh`: Bash script that:
    1. Creates `docker/models/` directory structure
    2. Downloads sherpa-onnx pre-built model archives for: whisper-large-v3 ONNX, Parakeet-TDT ONNX, pyannote segmentation model, 3D-Speaker embedding model (from sherpa-onnx releases on GitHub)
    3. Downloads/guides for Qwen3-ASR-1.7B (or 0.6B) weights — since this serves via vLLM, may need HuggingFace download. Document that this step must be done on internet-connected machine ONLY, NEVER at runtime.
    4. Verifies checksums
    5. Creates `docker/models/qwen3-asr-1.7b/`, `docker/models/whisper-large-v3/`, `docker/models/parakeet-tdt/`, `docker/models/pyannote-segmentation/`, `docker/models/3dspeaker-embedding/`
  - `docker/models/.gitignore`: `*` (ignore all, but keep dir structure in git via `.gitkeep` in empty dirs)
  - DOCUMENT: script is for build-time on internet-connected machine only. Runtime environment reads from these directories baked into images.
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `bash scripts/fetch-models.sh` (on internet-connected machine); `ls docker/models/qwen3-asr-1.7b/` shows model files; checksum verification passes

### Task 6: Smoke tests for each service
- **WHERE**: `services/asr-secondary/tests/smoke.rs`, `services/asr-tertiary/tests/smoke.rs`, `services/diarization/tests/smoke.rs`, `services/asr-primary/tests/test_smoke.py`
- **HOW**:
  - Write failing smoke tests FIRST (RED phase).
  - Each test: start service (or use test fixture), send known audio bytes, assert response shape and basic correctness.
  - For Rust services: use `tokio::test` with test HTTP server binding to random port.
  - For Python: pytest with FastAPI TestClient.
  - Fixture audio: short WAV files (2-5 seconds) with known content (can be synthetic or from a test dataset).
  - Don't assert on exact transcript text — assert that response has expected fields, non-empty text, reasonable confidence ranges.
- **Category**: `unspecified-high` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p asr-secondary --test smoke` (all smoke tests pass); `cd services/asr-primary && pytest tests/test_smoke.py` passes

### Task 7: Model service Docker compose integration
- **WHERE**: `docker/docker-compose.yml` (extend from Phase 01)
- **HOW**: Add model service entries to compose:
  ```yaml
  asr-primary:
    build: ../services/asr-primary
    ports: ["8000:8000"]
    volumes: ["./models:/models:ro"]
    deploy:
      resources:
        reservations:
          devices: [{driver: nvidia, count: 1, capabilities: [gpu]}]
  asr-secondary:
    build: ../services/asr-secondary
    ports: ["8001:8080"]
    volumes: ["./models:/models:ro"]
  asr-tertiary:
    build: ../services/asr-tertiary
    ports: ["8002:8080"]
    volumes: ["./models:/models:ro"]
  diarization:
    build: ../services/diarization
    ports: ["8003:8080"]
    volumes: ["./models:/models:ro"]
  ```
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `docker compose up --build` starts all 4 model services; each responds on its port

## Acceptance Criteria
- [ ] All 4 model services build and respond to curl with correct output on sample audio
- [ ] `scripts/fetch-models.sh` populates `docker/models/` with all required model files
- [ ] Smoke tests pass for all 4 services
- [ ] `docker compose up` starts redis + postgres + all 4 model services
- [ ] Dockerfiles for each service include proper healthchecks (no external network dependency)
- [ ] Each Rust service has `#[tracing::instrument]` on its handler functions

## Commit Strategy
Branch: `phase-02-models`
Atomic commits:
1. `feat(asr-primary): add vLLM Qwen3-ASR server with logprobs support`
2. `feat(asr-secondary): add sherpa-onnx Whisper large-v3 server`
3. `feat(asr-tertiary): add sherpa-onnx Parakeet-TDT server`
4. `feat(diarization): add sherpa-onnx speaker diarization server`
5. `chore: add fetch-models.sh script with checksum verification`
6. `test: add smoke tests for all model-serving services`
7. `chore: integrate model services into docker-compose`


---

## Live Model Services (PRD: live transcripts §4.2)

The live transcription system adds streaming ASR models optimized for speed over accuracy. These share the sherpa-onnx pattern from the async model services but use streaming/streaming transducer models.

### Task 8: asr-live-fallback (Rust/sherpa-onnx — broad multilingual streaming)
- **WHERE**: `services/asr-live-fallback/Cargo.toml`, `services/asr-live-fallback/src/main.rs`, `services/asr-live-fallback/src/handler.rs`, `services/asr-live-fallback/Dockerfile`
- **HOW**:
  - Axum server with WebSocket endpoint `ws://.../stream` accepting chunked audio via `sap-live-core` chunk frames
  - Streaming recognizer: sherpa-onnx `OnlineRecognizer` with FunASR-MLT-Nano or equivalent broad multilingual model
  - Per-chunk partial results emitted as JSON events (`PartialText`, `FinalText`)
  - Endpoint `GET /health`
  - Model weights from `docker/models/funasr-mlt-nano/`
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p asr-live-fallback` (streaming handler test with chunked audio fixture); `docker build`; curl WebSocket test

### Task 9: asr-live-fast-en (Rust/sherpa-onnx — English streaming Zipformer)
- **WHERE**: `services/asr-live-fast-en/Cargo.toml`, `services/asr-live-fast-en/src/main.rs`, `services/asr-live-fast-en/src/handler.rs`, `services/asr-live-fast-en/Dockerfile`
- **HOW**:
  - Same pattern as asr-live-fallback but using streaming Zipformer (or Parakeet-TDT streaming) for English
  - Lower latency target: sub-500ms per partial
  - Model weights from `docker/models/zipformer-en/`
  - Note: this is ONE example fast-tier language. Additional languages (`asr-live-fast-zh`, `asr-live-fast-ko`, etc.) follow same pattern with appropriate per-language models per PRD live §9.5
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p asr-live-fast-en`; `docker build`; WebSocket streaming test

### Task 10: Update fetch-models.sh for live models
- **WHERE**: `scripts/fetch-models.sh` (extend)
- **HOW**: Add downloads for:
  - FunASR-MLT-Nano ONNX export → `docker/models/funasr-mlt-nano/`
  - Streaming Zipformer English → `docker/models/zipformer-en/`
  - VAD model (earshot uses its own, but verify compatibility) — also add sherpa-onnx VAD model for turn detection
  - Language ID (LID) model for fast-vs-fallback routing (sherpa-onnx spoken language identification)
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `bash scripts/fetch-models.sh` populates all live model directories

### Updated Acceptance Criteria
- [ ] asr-live-fallback accepts streaming audio and returns partial results
- [ ] asr-live-fast-en returns partials with sub-500ms latency
- [ ] Live model services have `/health` endpoints
- [ ] fetch-models.sh downloads all live model weights

### Updated Commit Strategy (additions)
8. `feat(asr-live-fallback): add broad multilingual streaming ASR server`
9. `feat(asr-live-fast-en): add English fast-tier streaming ASR server`
10. `chore: add live model downloads to fetch-models.sh`
