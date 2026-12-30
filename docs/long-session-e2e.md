# Long-session end-to-end test

The long-session scenario exercises the full recording path: chunked upload through the
public recordings API, session assembly, chunked multi-model ASR, whole-file diarization,
speaker snippet enrollment and matching, transcript readback, and assembled-audio
readback. It is local only: the test is `#[ignore]`d and no CI workflow runs it.

## Fake-model run (no GPU)

The fake run generates a one-hour, two-speaker WebM/Opus session with `ffmpeg`/libopus. It
contains alternating speaker turns, long silences, and a short trailing utterance that lands
in the final bounded ASR window. Fake deterministic engines sit behind the **real** HTTP
handlers in `services/onnx-whisper`, `services/onnx-parakeet` and
`services/onnx-diarization`, so the run checks:

- `onnx-diarization`'s 512 MiB request limit with the full decoded one-hour 16 kHz WAV
  (~115 MB, well over Axum's default 2 MiB limit);
- WAV decoding in the ASR handlers and the shared decoder in the diarization handler;
- 30-second chunked ASR windows, ROVER merging, empty-window handling over long silences,
  and short trailing-window processing;
- diarization speaker assignment, durable transport of the assembled WebM bytes, and
  speaker matching against enrolled samples.

Requirements:

- Postgres reachable through `TEST_DATABASE_URL` (default
  `postgres://sap:sap@localhost:5432/sap_test`). The scenario locks `pg_advisory_lock(424242)`
  and truncates the platform tables, so point it at a disposable test database.
- `ffmpeg` with `libopus`.
- The native `sherpa-onnx` shared libraries needed to link model-service tests:
  `SHERPA_ONNX_LIB_DIR`/`LD_LIBRARY_PATH` pointing at the v2.0.4 shared-lib release (the
  same archive CI installs).

Run:

```bash
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap_test \
  cargo test -p sap-e2e --test long_session hour_long_two_speaker_webm_through_fake_models -- --ignored --nocapture
```

On a CPU-only development machine in a debug build this takes roughly three minutes,
mostly decoding and resampling the one-hour Opus file. Fixture generation itself takes a
few seconds.

The fixture schedule covered by the test is deterministic:
`crates/sap-e2e/src/fixture.rs`. The scenario builds its transcriber and validates the
endpoint configuration before mutating the test database, and cleans up created entities,
background tasks, and its temporary audio directory on both success and error paths.

## Local end-to-end mode integration point (#58)

The #58 local end-to-end mode (PR #89) is not part of this PR's base branch. The scenario
is implemented in the `sap-e2e` crate with a public library API that #58 can register
directly once it lands:

- `sap_e2e::generate_session(duration_seconds)` builds a two-speaker WebM/Opus fixture
  with long silences and a short trailing window, plus matching enrollment WAV samples.
- `sap_e2e::run_fake_long_session(seconds)` runs the fixture through the API, workers and
  real model-service handlers with fake engines.
- `sap_e2e::run_real_long_session_from_env()` runs a supplied recording and speaker samples
  through the same path against real model service URLs.
- `sap_e2e::validate_report(&report)` applies the structural checks shared with #58:
  non-empty transcript/words, ordered timestamps, starts before ends, and times within the
  recording duration.

The `long-session` scenario should be registered in #58's scenario/filter registry to call
`run_fake_long_session` for the fast no-GPU check and `run_real_long_session_from_env` (or
the same underlying functions) for the real-model mode, reporting failures by recording
and stage in the #58 report. Because #58 is not in this PR's base branch, that registration
cannot be exercised here; the API and entrypoints are stable for it to call.

## RTX 4090 real-weight run (2-3 hours)

This procedure runs the same upload/assembly/ASR/diarization/speaker-matching path against
real model weights on the RTX 4090 host. The model services are shared and only the public
API path differs from production by using the in-process test API/worker harness.

1. Fetch weights on an internet-connected build host:

   ```bash
   scripts/fetch-models.sh
   ```

2. Start Postgres and the ONNX services (Whisper, Parakeet, and diarization with its
   embedding model). The `asr` and `diarization` compose profiles publish them on
   loopback only:

   ```bash
   docker compose -f docker/platform-compose.yml \
     --profile asr --profile diarization up -d --build \
     postgres onnx-whisper onnx-parakeet onnx-diarization
   ```

   Qwen3-ASR is optional; starting the shared Rust GPU worker
   (`--profile gpu-worker` with `SAP_GPU_CONFIG` and a `transcribe_cpp` pipeline) does not
   expose the removed `qwen_chat` HTTP service, so the long-session scenario below uses the
   Whisper and Parakeet HTTP endpoints.

3. Prepare a two-speaker WebM/Opus recording of the target duration (2-3 hours) and two
   enrollment WAV clips, one per speaker, at 16 kHz mono. For example, extract ten seconds
   from a known turn:

   ```bash
   mkdir -p /srv/sap-eval/long-session
   ffmpeg -i two-speakers.webm -c:a libopus -b:a 24k \
     /srv/sap-eval/long-session/two-speakers-2h.webm
   ffmpeg -ss 0:00:10 -t 10 -i two-speakers.webm -ac 1 -ar 16000 -c:a pcm_s16le \
     /srv/sap-eval/long-session/speaker-a.wav
   ffmpeg -ss 0:00:25 -t 10 -i two-speakers.webm -ac 1 -ar 16000 -c:a pcm_s16le \
     /srv/sap-eval/long-session/speaker-b.wav
   ```

4. Create a disposable database (the scenario truncates platform tables) and run the real
   model scenario. A 2-3 hour run needs several hours of timeout headroom; the default is
   six hours.

   ```bash
   psql postgres://sap:sap@localhost:5432/postgres -c 'CREATE DATABASE sap_long_session'
   TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap_long_session \
     LONG_SESSION_AUDIO=/srv/sap-eval/long-session/two-speakers-2h.webm \
     LONG_SESSION_SPEAKER_A=/srv/sap-eval/long-session/speaker-a.wav \
     LONG_SESSION_SPEAKER_B=/srv/sap-eval/long-session/speaker-b.wav \
     LONG_SESSION_TIMEOUT_SECONDS=21600 \
     SAP_ASR_URL=http://127.0.0.1:8081 \
     SAP_ASR_TERTIARY_URL=http://127.0.0.1:8084 \
     SAP_DIARIZATION_URL=http://127.0.0.1:8082 \
     SAP_EMBEDDING_URL=http://127.0.0.1:8082 \
     cargo test -p sap-e2e --test long_session real_model_long_session_from_env -- --ignored --nocapture
   ```

   `LONG_SESSION_MEDIA_TYPE` defaults to `audio/webm`. `SAP_ASR_URL` is Whisper and
   `SAP_ASR_TERTIARY_URL` is Parakeet; an optional legacy `SAP_ASR_PRIMARY_URL` may point at
   a compatible external HTTP primary bridge, but the default Compose stack no longer
   provides the removed Python Qwen HTTP service. The scenario requires at least one ASR
   URL and a diarization URL; supplying both speaker samples requires `SAP_EMBEDDING_URL`
   and checks that both enrolled external IDs appear in the final transcript. The historical
   2-hour RTX 4090 run recorded below used the former Python Qwen3-ASR primary plus
   Parakeet tertiary.

5. Expected result: the recording reaches `ready`, the final transcript is non-empty with
   ordered timestamps inside the decoded duration, the assembled audio bytes match the
   uploaded WebM/Opus file, and (when samples are enrolled) both speakers are matched. A
   3-hour recording decodes to ~346 MB of 16 kHz mono PCM16 WAV for `/diarize`, which is
   inside the service's 512 MiB body limit; the diarization service buffers the body and
   decoded samples in memory, so allow roughly 1 GB of extra heap per large request.

### Run record

The fake-model run remains the verified CI-independent path; this record captures the
manual real-weight run on the RTX 4090 host.

| Host | Models | Recording | Result |
|---|---|---|---|
| NVIDIA GeForce RTX 4090 host (32-core CPU) | Historical pre-Rust-worker run: Qwen3-ASR-1.7B (`Qwen/Qwen3-ASR-1.7B-hf`, revision `bcd2b5b`, bf16 CUDA via removed Python service), Parakeet-TDT 0.6B v3 (int8 ONNX), Pyannote segmentation 3.0 + 3D-Speaker embedding | 2-hour (7200.008 s) two-speaker WebM/Opus (24 kbps) with long silences and a trailing utterance, plus two 10 s enrolled speaker WAVs | Passed (373 s): non-empty transcript with ordered timestamps inside the duration, both enrolled speakers matched, assembled bytes equal the uploaded WebM. Run 2026-12-27. |
