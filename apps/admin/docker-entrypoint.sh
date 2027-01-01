#!/bin/sh
set -eu

if [ "${ADMIN_SKIP_MIGRATE:-false}" != "true" ]; then
  bun /app/admin-migrate.js
fi

case "${1:-}" in
  ""|server)
    exec bun /app/apps/admin/server.js
    ;;
  *)
    exec bun /app/admin-cli.js "$@"
    ;;
esac
