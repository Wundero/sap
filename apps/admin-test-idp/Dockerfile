FROM oven/bun:1.5
WORKDIR /app

RUN apt-get update \
    && apt-get install -y --no-install-recommends openssl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 idp \
    && useradd --system --uid 10001 --gid idp --home-dir /nonexistent --shell /usr/sbin/nologin idp

COPY package.json ./
RUN bun install --production
COPY server.ts dev-fixtures.ts tsconfig.json ./
COPY scripts ./scripts
RUN chown -R idp:idp /app

USER idp
EXPOSE 8090

HEALTHCHECK --interval=10s --timeout=3s --start-period=5s --retries=5 \
    CMD bun -e 'fetch("http://127.0.0.1:" + (process.env.IDP_PORT || "8090") + "/health").then((r) => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))'

CMD ["bun", "run", "server.ts"]
