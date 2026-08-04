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
RUN cargo build --release -p dlq-worker

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends libssl3 ca-certificates curl && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/dlq-worker /usr/local/bin/dlq-worker
ENV REDIS_URL=redis://redis:6379
EXPOSE 8090
HEALTHCHECK --interval=10s --timeout=3s --retries=5 CMD curl -f http://localhost:8090/health || exit 1
CMD ["dlq-worker"]
