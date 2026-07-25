# Multi-stage Dockerfile for asr-live-fallback.
#
# Builds the Rust service with cargo-chef and bundles the sherpa-onnx shared
# libraries needed at runtime.

# Stage 1: Builder
FROM rust:1.91-bookworm AS builder

# Install cargo-chef for dependency caching.
RUN cargo install cargo-chef --locked

# Install tools needed to fetch sherpa-onnx pre-built libraries.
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

# Copy workspace manifests and sources. Workspace crates are local dependencies,
# so their sources must be present for cargo metadata and cargo-chef.
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY services/ services/

# Prepare dependency recipe.
RUN cargo chef prepare --recipe-path recipe.json

# Build dependencies (cached layer).
RUN cargo chef cook --release --recipe-path recipe.json -p asr-live-fallback

# cargo-chef stubs workspace crate sources during `cook`. Restore the real
# sources before building the service binary.
RUN rm -rf crates services
COPY crates/ crates/
COPY services/ services/

# Build the service binary.
RUN cargo build --release -p asr-live-fallback

# Stage 2: Runtime
FROM debian:bookworm-slim AS runtime

# Install runtime dependencies.
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    libasound2 \
    curl \
    && rm -rf /var/lib/apt/lists/*

# Create non-root user.
RUN useradd --create-home --shell /bin/bash sap

# Copy binary.
COPY --from=builder /build/target/release/asr-live-fallback /usr/local/bin/asr-live-fallback

# Copy sherpa-onnx shared libraries and configure the dynamic linker.
ARG SHERPA_ONNX_VERSION=1.13.4
COPY --from=builder /opt/sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib /opt/sherpa-onnx
ENV LD_LIBRARY_PATH=/opt/sherpa-onnx/lib

# Create config and data directories.
RUN mkdir -p /etc/sap /data/audio && chown -R sap:sap /etc/sap /data/audio

USER sap
WORKDIR /data/audio

EXPOSE 8080

# Healthcheck with no external network dependency.
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:8080/health || exit 1

ENV RUST_LOG=info
ENV LIVE_FALLBACK_MODEL_PATH=/models/funasr-mlt-nano

CMD ["/usr/local/bin/asr-live-fallback"]
