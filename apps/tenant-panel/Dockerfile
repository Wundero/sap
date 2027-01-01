# syntax=docker/dockerfile:1
FROM oven/bun:1.5 AS builder
WORKDIR /app

COPY . .
RUN bun install --frozen-lockfile
RUN bun run --cwd apps/tenant-panel build
RUN cd apps/tenant-panel && bun build src/lib/server/migrate.ts --target bun --outfile /app/tenant-migrate.js

FROM oven/bun:1.5 AS runtime
WORKDIR /app

RUN groupadd --system --gid 10001 tenant \
    && useradd --system --uid 10001 --gid tenant --home-dir /nonexistent --shell /usr/sbin/nologin tenant

ENV NODE_ENV=production \
    PORT=3000 \
    HOSTNAME=0.0.0.0 \
    TENANT_MIGRATIONS_DIR=/app/drizzle

COPY --from=builder /app/apps/tenant-panel/.next/standalone /app
COPY --from=builder /app/apps/tenant-panel/.next/static /app/apps/tenant-panel/.next/static
COPY --from=builder /app/apps/tenant-panel/drizzle /app/drizzle
COPY --from=builder /app/tenant-migrate.js /app/tenant-migrate.js
COPY --from=builder /app/apps/tenant-panel/docker-entrypoint.sh /app/docker-entrypoint.sh
RUN chmod +x /app/docker-entrypoint.sh && chown -R tenant:tenant /app

USER tenant
EXPOSE 3000

HEALTHCHECK --interval=15s --timeout=5s --start-period=20s --retries=5 \
    CMD bun -e 'fetch("http://127.0.0.1:" + (process.env.PORT || "3000") + "/api/health").then((r) => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))'

ENTRYPOINT ["/app/docker-entrypoint.sh"]
