# syntax=docker/dockerfile:1
FROM lukemathwalker/cargo-chef:latest-rust-1.99.1 AS chef
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder

# Disable the local sccache wrapper used in the workspace Cargo.toml.
ENV RUSTC_WRAPPER=""

# Build tooling for C/CMake dependencies (for example aws-lc-sys via rustls).
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    cmake \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

COPY --from=planner /app/recipe.json recipe.json
COPY --from=planner /app/vendor vendor
RUN cargo chef cook --release --recipe-path recipe.json --package sap-server

COPY . .
RUN cargo build --release --package sap-server --bin sap

FROM debian:trixie-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    ffmpeg \
    && rm -rf /var/lib/apt/lists/*

RUN groupadd --system --gid 10001 sap \
    && useradd --system --uid 10001 --gid sap --home-dir /nonexistent --shell /usr/sbin/nologin sap \
    && mkdir -p /app /var/lib/sap/audio \
    && chown -R sap:sap /app /var/lib/sap

WORKDIR /app

COPY --from=builder /app/target/release/sap /usr/local/bin/sap
COPY --from=builder /app/THIRD_PARTY_NOTICES.md /app/LICENSE-MIT /app/LICENSE-APACHE /app/config/tinyasr-models.json /usr/share/doc/sap/

ENV SAP_AUDIO_DIR=/var/lib/sap/audio
EXPOSE 8080

USER sap

# Worker-only processes do not serve the API or /health.
HEALTHCHECK --interval=10s --timeout=3s --start-period=15s --retries=5 \
    CMD case ",${SAP_ROLES:-api,worker}," in *,api,*|*,api-only,*|*,live,*) port="${SAP_BIND##*:}"; curl -fsS "http://127.0.0.1:${port:-8080}/health" >/dev/null || exit 1 ;; *) exit 0 ;; esac

ENTRYPOINT ["sap"]
