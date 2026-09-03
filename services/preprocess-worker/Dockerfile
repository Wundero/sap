FROM rust:latest AS chef
WORKDIR /app
RUN cargo install cargo-chef

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
RUN cargo build --release -p preprocess-worker

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends libssl3 ca-certificates curl && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/preprocess-worker /usr/local/bin/preprocess-worker
ENV SAP_REDIS_URL=redis://redis:6379
ENV SHARED_VOLUME_PATH=/tmp/sap-audio
ENV HEALTH_PORT=9101
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:9101/health || exit 1
CMD ["preprocess-worker"]
