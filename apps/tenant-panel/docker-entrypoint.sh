#!/bin/sh
set -eu

if [ "${TENANT_SKIP_MIGRATE:-false}" != "true" ]; then
  bun /app/tenant-migrate.js
fi

exec bun /app/apps/tenant-panel/server.js
