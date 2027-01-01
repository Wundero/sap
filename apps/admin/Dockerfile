# syntax=docker/dockerfile:1
FROM oven/bun:1.5 AS builder
WORKDIR /app

COPY . .
RUN bun install --frozen-lockfile
RUN bun run --cwd apps/admin build
RUN cd apps/admin && bun build src/lib/server/migrate.ts --target bun --outfile /app/admin-migrate.js
RUN cd apps/admin && bun build src/cli/panel.ts --target bun --outfile /app/admin-cli.js

FROM oven/bun:1.5 AS runtime
WORKDIR /app

RUN groupadd --system --gid 10001 admin \
    && useradd --system --uid 10001 --gid admin --home-dir /nonexistent --shell /usr/sbin/nologin admin

ENV NODE_ENV=production \
    PORT=3000 \
    HOSTNAME=0.0.0.0 \
    ADMIN_MIGRATIONS_DIR=/app/drizzle

COPY --from=builder /app/apps/admin/.next/standalone /app
COPY --from=builder /app/apps/admin/.next/static /app/apps/admin/.next/static
COPY --from=builder /app/apps/admin/drizzle /app/drizzle
COPY --from=builder /app/admin-migrate.js /app/admin-migrate.js
COPY --from=builder /app/admin-cli.js /app/admin-cli.js
COPY --from=builder /app/apps/admin/docker-entrypoint.sh /app/docker-entrypoint.sh
RUN chmod +x /app/docker-entrypoint.sh && chown -R admin:admin /app

USER admin
EXPOSE 3000

HEALTHCHECK --interval=15s --timeout=5s --start-period=20s --retries=5 \
    CMD bun -e 'fetch("http://127.0.0.1:" + (process.env.PORT || "3000") + "/api/health").then((r) => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))'

ENTRYPOINT ["/app/docker-entrypoint.sh"]
