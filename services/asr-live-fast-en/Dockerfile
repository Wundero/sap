# Multi-stage build for the English Zipformer live ASR service.
FROM lukemathwalker/cargo-chef:latest-rust-1 AS chef
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
ARG SHERPA_ONNX_VERSION=1.13.4
RUN apt-get update \
    && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN curl -sL \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/v${SHERPA_ONNX_VERSION}/sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib.tar.bz2" \
    | tar -xj -C /opt
ENV SHERPA_ONNX_LIB_DIR=/opt/sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib/lib
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
RUN cargo build --release -p asr-live-fast-en

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/*
ARG SHERPA_ONNX_VERSION=1.13.4
COPY --from=builder /opt/sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib/lib /usr/local/lib
COPY --from=builder /app/target/release/asr-live-fast-en /usr/local/bin/asr-live-fast-en
RUN ldconfig
ENV ZIPFORMER_EN_MODEL_PATH=/models/zipformer-en
EXPOSE 8080
CMD ["asr-live-fast-en"]
