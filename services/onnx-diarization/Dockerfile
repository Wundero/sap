# syntax=docker/dockerfile:1
FROM lukemathwalker/cargo-chef:latest-rust-1.99.1 AS chef
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder

# Disable the local sccache wrapper used in the workspace Cargo.toml.
ENV RUSTC_WRAPPER=""

# Install build tooling required by sherpa-onnx-sys.
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    cmake \
    curl \
    libclang-dev \
    && rm -rf /var/lib/apt/lists/*

# Download pre-built sherpa-onnx shared libraries so the Rust crate can link.
ENV SHERPA_ONNX_VERSION=2.0.4
RUN curl -sL -o sherpa-onnx-lib.tar.bz2 \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/v${SHERPA_ONNX_VERSION}/sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib.tar.bz2" \
    && tar -xjf sherpa-onnx-lib.tar.bz2 \
    && mv "sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib" sherpa-onnx-lib \
    && rm sherpa-onnx-lib.tar.bz2
ENV SHERPA_ONNX_LIB_DIR=/app/sherpa-onnx-lib/lib

COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json

COPY . .
RUN cargo build --release -p onnx-diarization

FROM debian:trixie-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    libgomp1 \
    libstdc++6 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Copy the native libraries next to the binary so the rpath added by the build script resolves.
COPY --from=builder /app/sherpa-onnx-lib /app/sherpa-onnx-lib
ENV LD_LIBRARY_PATH=/app/sherpa-onnx-lib/lib
COPY --from=builder /app/target/release/onnx-diarization /usr/local/bin/onnx-diarization
COPY --from=builder /app/THIRD_PARTY_NOTICES.md /app/LICENSE-MIT /app/LICENSE-APACHE /usr/share/doc/sap/

ENV SEGMENTATION_MODEL_PATH=/models/pyannote-segmentation
ENV EMBEDDING_MODEL_PATH=/models/3dspeaker-embedding
ENV PORT=8080

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:8080/health || exit 1

CMD ["onnx-diarization"]
