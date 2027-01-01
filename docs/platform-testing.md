# Unified platform test containers

Start the Postgres and SeaweedFS S3-compatible services used by the new platform:

```bash
docker compose -f docker/platform-compose.yml up -d postgres s3
```

This exposes Postgres on `5432` and S3 on `8333`, with bucket `my-bucket` and credentials
`admin` / `secret`. A plain `docker compose up -d` also starts the `sap-server` API
container on port `8080`; use the explicit `postgres s3` service list when running the
server on the host. See [platform-deployment.md](platform-deployment.md) for the full
container stack and model profiles.

Run the database-backed tests against it:

```bash
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap \
  cargo test -p sap-store
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap \
  cargo test -p sap-worker
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap \
  cargo test -p sap-server
```

Run the S3 store test against SeaweedFS, covering a small object and a multipart upload:

```bash
TEST_S3_ENDPOINT=http://localhost:8333 REQUIRE_S3_TESTS=1 \
  cargo test -p sap-audio-store --features s3 --test s3_integration
```

`TEST_S3_BUCKET`, `TEST_S3_REGION`, `TEST_S3_ACCESS_KEY`, and `TEST_S3_SECRET_KEY` override
the defaults (`my-bucket`, `us-east-1`, `admin`, `secret`). The test skips when
`TEST_S3_ENDPOINT` is unset unless `REQUIRE_S3_TESTS=1` makes it fail. SeaweedFS is pinned
to `4.59` in the compose file.

Cluster logic and the local two-node iroh smoke test need no Postgres or external relay:

```bash
cargo test -p sap-cluster
```

The local smoke test binds `127.0.0.1` with relay disabled; real multi-host relay/NAT and
DNS discovery verification require a real multi-node deployment.

## Long-session end-to-end test

The local long-session scenario is ignored by default and does not run in CI. It sends a
generated one-hour, two-speaker WebM/Opus session through upload, assembly, chunked ASR,
diarization and speaker matching using fake engines behind the real ONNX service HTTP
handlers, and checks the diarization 512 MiB body limit and audio formats without a GPU.

```bash
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap_test \
  cargo test -p sap-e2e --test long_session hour_long_two_speaker_webm_through_fake_models -- --ignored
```

It requires `ffmpeg` with `libopus`, a disposable Postgres database, and the sherpa-onnx
shared libraries (`SHERPA_ONNX_LIB_DIR`/`LD_LIBRARY_PATH`). See
[long-session-e2e.md](long-session-e2e.md) for the fake and RTX 4090 real-weight
procedures and the #58 integration point.

## Python model services

The Python model services use `uv` with per-service lockfiles and virtual environments.
Their FastAPI tests do not require GPU libraries:

```bash
(cd services/vllm-qwen3-tts && uv sync && uv run pytest)
(cd services/torch-chatterbox && uv sync && uv run pytest)
```

GPU speech models are Rust (`crates/sap-gpu-worker`); run `cargo test -p sap-gpu-worker`
and `cargo test -p sap-gpu-worker --features engine` without model weights. Real-weight
and CUDA verification is manual on a GPU host.

Install the GPU/model runtime dependencies into a service venv with
`uv sync --extra model`. Containers run `uv sync --frozen --no-dev --extra model`.
