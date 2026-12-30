FROM rust:latest AS chef
WORKDIR /app
RUN cargo install cargo-chef

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
RUN curl -fsSL -o /tmp/sherpa-onnx.tar.bz2 \
        "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-linux-x64-shared-lib.tar.bz2" \
    && mkdir -p /opt/sherpa-onnx \
    && tar -xjf /tmp/sherpa-onnx.tar.bz2 -C /opt/sherpa-onnx --strip-components=1 \
    && rm /tmp/sherpa-onnx.tar.bz2
ENV SHERPA_ONNX_LIB_DIR=/opt/sherpa-onnx/lib

COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json --package onnx-parakeet
COPY . .
RUN cargo build --release --package onnx-parakeet

FROM debian:trixie-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends libgomp1 libstdc++6 libssl3 ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /opt/sherpa-onnx/lib /usr/local/lib
RUN ldconfig
COPY --from=builder /app/target/release/onnx-parakeet /usr/local/bin/onnx-parakeet
COPY --from=builder /app/THIRD_PARTY_NOTICES.md /app/LICENSE-MIT /app/LICENSE-APACHE /usr/share/doc/sap/

ENV PORT=8080
ENV PARAKEET_MODEL_PATH=/models/parakeet-tdt
EXPOSE 8080
HEALTHCHECK --interval=10s --timeout=3s --retries=5 CMD curl -f http://localhost:8080/health || exit 1
CMD ["onnx-parakeet"]
