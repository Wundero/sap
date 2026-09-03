# Multi-stage Dockerfile for the live gateway.
#
# Builds with the `sherpa` feature (Whisper-based language identification) and
# bundles the sherpa-onnx shared libraries needed at runtime. Local dev builds
# omit `sherpa` (native libs absent), so LID gracefully degrades to fallback.

# Stage 1: Builder
FROM rust:1.91-bookworm AS builder

RUN cargo install cargo-chef --locked

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    bzip2 \
    && rm -rf /var/lib/apt/lists/*

# Download and extract sherpa-onnx shared libraries.
ARG SHERPA_ONNX_VERSION=1.13.4
RUN curl -L -o /tmp/sherpa-onnx.tar.bz2 \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/v${SHERPA_ONNX_VERSION}/sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib.tar.bz2" \
    && tar -xjf /tmp/sherpa-onnx.tar.bz2 -C /opt \
    && rm /tmp/sherpa-onnx.tar.bz2
ENV SHERPA_ONNX_LIB_DIR=/opt/sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib/lib

WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY services/ services/

RUN cargo chef prepare --recipe-path recipe.json

RUN cargo chef cook --release --recipe-path recipe.json -p live-gateway --features sherpa

RUN rm -rf crates services
COPY crates/ crates/
COPY services/ services/

RUN cargo build --release -p live-gateway --features sherpa

# Stage 2: Runtime
FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    curl \
    && rm -rf /var/lib/apt/lists/*

RUN useradd --create-home --shell /bin/bash sap

COPY --from=builder /build/target/release/live-gateway /usr/local/bin/live-gateway

ARG SHERPA_ONNX_VERSION=1.13.4
COPY --from=builder /opt/sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib /opt/sherpa-onnx
ENV LD_LIBRARY_PATH=/opt/sherpa-onnx/lib

RUN mkdir -p /data/audio && chown -R sap:sap /data/audio

USER sap
WORKDIR /data/audio

EXPOSE 8090

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:8090/health || exit 1

ENV RUST_LOG=info
ENV SAP_SHARED_VOLUME_PATH=/data/audio

CMD ["/usr/local/bin/live-gateway"]
