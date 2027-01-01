FROM rust:latest AS chef
WORKDIR /app
RUN cargo install cargo-chef

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
ARG TARGETARCH
COPY scripts/install-sherpa-onnx.sh /usr/local/bin/install-sherpa-onnx.sh
RUN chmod +x /usr/local/bin/install-sherpa-onnx.sh \
    && SHERPA_ONNX_ARCH="$TARGETARCH" /usr/local/bin/install-sherpa-onnx.sh /opt/sherpa-onnx
ENV SHERPA_ONNX_LIB_DIR=/opt/sherpa-onnx/lib

COPY --from=planner /app/recipe.json recipe.json
COPY --from=planner /app/vendor vendor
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
