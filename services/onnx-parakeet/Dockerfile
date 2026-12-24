# Multi-stage build for the onnx-parakeet Parakeet-TDT ASR service.
#
# Build context must be the repository root so that cargo-chef can see the
# workspace manifest and shared crates.

FROM lukemathwalker/cargo-chef:latest-rust-1.85 AS chef
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
# Install native sherpa-onnx shared libraries required for linking.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL -o /tmp/sherpa-onnx.tar.bz2 \
        "https://github.com/k2-fsa/sherpa-onnx/releases/download/v1.13.4/sherpa-onnx-v1.13.4-linux-x64-shared-lib.tar.bz2" \
    && mkdir -p /opt/sherpa-onnx \
    && tar -xjf /tmp/sherpa-onnx.tar.bz2 -C /opt/sherpa-onnx --strip-components=1 \
    && rm /tmp/sherpa-onnx.tar.bz2
ENV SHERPA_ONNX_LIB_DIR=/opt/sherpa-onnx/lib

COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json --package onnx-parakeet
COPY . .
RUN cargo build --release --package onnx-parakeet

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends libgomp1 libstdc++6 ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /opt/sherpa-onnx/lib /usr/local/lib
RUN ldconfig

COPY --from=builder /app/target/release/onnx-parakeet /usr/local/bin/onnx-parakeet

ENV PARAKEET_MODEL_PATH=/models/parakeet-tdt
EXPOSE 8080
CMD ["onnx-parakeet"]
