#!/usr/bin/env bash
set -euo pipefail

knope prepare-release

if git diff --cached --quiet; then
  echo "No release changes."
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    echo "changed=false" >> "$GITHUB_OUTPUT"
  fi
  exit 0
fi

# Knope updates package.json, but Bun owns the workspace lockfile format.
if ! git diff --cached --quiet -- 'packages/*/package.json'; then
  bun install --lockfile-only --ignore-scripts
  git add bun.lock
fi

if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
  echo "changed=true" >> "$GITHUB_OUTPUT"
fi
