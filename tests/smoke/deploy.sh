#!/usr/bin/env bash
# SAP Stack Deployment Smoke Test
#
# Usage:
#   bash tests/smoke/deploy.sh                    # default: docker compose
#   bash tests/smoke/deploy.sh --swarm            # against Swarm stack
#   bash tests/smoke/deploy.sh --host 10.0.0.5    # remote host (all services published)
#
# Prerequisites:
#   Stack deployed and all services healthy.
#   curl, jq installed on the test machine.
#   Test audio file at tests/e2e/fixtures/sample_audio.wav

set -euo pipefail

MODE="${1:-compose}"
COMPOSE_FILE="${SAP_COMPOSE_FILE:-docker/docker-compose.yml}"
GATEWAY_URL="${SAP_GATEWAY_URL:-http://localhost:3000}"
ADMIN_URL="${SAP_ADMIN_URL:-http://localhost:3001}"
TEST_AUDIO="${SAP_TEST_AUDIO:-tests/e2e/fixtures/sample_audio.wav}"
TIMEOUT_JOB=120   # seconds to wait for job completion
POLL_INTERVAL=5   # seconds between status polls

RED='\033[0;31m'
GREEN='\033[0;32m'
NC='\033[0m'

pass_count=0
fail_count=0

pass() { echo -e "${GREEN}[PASS]${NC} $1"; pass_count=$((pass_count + 1)); }
fail() { echo -e "${RED}[FAIL]${NC} $1"; fail_count=$((fail_count + 1)); }

# ─── Phase 1: Healthcheck Audit ─────────────────────────────────────

echo ""
echo "=== Phase 1: Healthcheck Audit ==="
echo ""

# Host-reachable services (ports published to the host).
HOST_ENDPOINTS=(
  "3000:/health:gateway"
  "8000:/health:asr-primary"
  "8001:/health:asr-secondary"
  "8002:/health:asr-tertiary"
  "8003:/health:diarization"
  "8004:/health:asr-live-fallback"
  "8005:/health:asr-live-fast-en"
  "8010:/health:tts-primary"
  "8011:/health:tts-fallback"
  "3120:/health:tts-gateway"
  "8090:/health:dlq-worker"
)

for entry in "${HOST_ENDPOINTS[@]}"; do
  IFS=':' read -r port path name <<< "$entry"
  url="http://localhost:${port}${path}"
  http_code=$(curl -s -o /dev/null -w "%{http_code}" "$url" --max-time 5 2>/dev/null || echo "000")
  if [ "$http_code" = "200" ]; then
    pass "$name ($url) → 200"
  else
    fail "$name ($url) → $http_code (expected 200)"
  fi
done

# Internal-only workers: their /health ports are NOT published to the host.
# In compose mode, probe them from inside their container via `docker compose exec`.
WORKER_HEALTH_PORTS=(
  "preprocess-worker:9101"
  "diarize-worker:9102"
  "transcribe-worker:9103"
  "align-merge-worker:9104"
  "escalate-reconcile-worker:9105"
  "speaker-label-worker:9106"
  "finalize-worker:9107"
)

if [ "$MODE" = "compose" ]; then
  for entry in "${WORKER_HEALTH_PORTS[@]}"; do
    IFS=':' read -r svc port <<< "$entry"
    code=$(docker compose -f "$COMPOSE_FILE" exec -T "$svc" \
      curl -s -o /dev/null -w "%{http_code}" "http://localhost:${port}/health" \
      --max-time 5 2>/dev/null || echo "000")
    if [ "$code" = "200" ]; then
      pass "$svc (internal :${port}/health) → 200"
    else
      fail "$svc (internal :${port}/health) → $code (expected 200)"
    fi
  done
else
  echo "(skipping internal worker health probes in $MODE mode — use 'docker service ls' for worker replica status)"
fi

# Admin healthcheck
admin_health=$(curl -s "$ADMIN_URL/api/health" --max-time 5 2>/dev/null || echo '{"status":"error"}')
if echo "$admin_health" | jq -e '.status == "ok"' > /dev/null 2>&1; then
  pass "admin dashboard ($ADMIN_URL/api/health) → ok"
else
  fail "admin dashboard ($ADMIN_URL/api/health) → $(echo "$admin_health" | head -c 100)"
fi

# ─── Phase 2: End-to-End Pipeline Test ──────────────────────────────

echo ""
echo "=== Phase 2: End-to-End Pipeline Test ==="
echo ""

if [ ! -f "$TEST_AUDIO" ]; then
  fail "test audio file not found: $TEST_AUDIO"
else
  pass "test audio file exists: $TEST_AUDIO"
fi

echo "Submitting job to $GATEWAY_URL/jobs ..."

submit_response=$(curl -s -X POST "$GATEWAY_URL/jobs" \
  -F "audio=@$TEST_AUDIO" \
  -F "webhook_url=http://localhost:9999/callback" \
  --max-time 30 2>/dev/null)

job_id=$(echo "$submit_response" | jq -r '.jobId // empty')
if [ -n "$job_id" ]; then
  pass "job submitted: jobId=$job_id"
else
  fail "job submission failed: $(echo "$submit_response" | head -c 200)"
  echo ""
  echo "=== Results ==="
  echo "Passed: $pass_count"
  echo "Failed: $fail_count"
  exit 1
fi

# Poll for completion
echo "Polling for job completion (timeout: ${TIMEOUT_JOB}s) ..."
elapsed=0
job_status="pending"
while [ "$elapsed" -lt "$TIMEOUT_JOB" ]; do
  status_response=$(curl -s "$GATEWAY_URL/jobs/$job_id" --max-time 5 2>/dev/null || echo '{}')
  job_status=$(echo "$status_response" | jq -r '.status // "unknown"')

  case "$job_status" in
    completed)
      pass "job completed in ${elapsed}s"
      break
      ;;
    failed)
      fail "job failed: $(echo "$status_response" | jq -r '.errorMessage // "unknown error"')"
      break
      ;;
    *)
      sleep "$POLL_INTERVAL"
      elapsed=$((elapsed + POLL_INTERVAL))
      ;;
  esac
done

if [ "$job_status" != "completed" ]; then
  fail "job did not complete within ${TIMEOUT_JOB}s (status: $job_status)"
fi

# ─── Phase 3: Result Validation ─────────────────────────────────────

echo ""
echo "=== Phase 3: Result Validation ==="
echo ""

result_response=$(curl -s "$GATEWAY_URL/jobs/$job_id/result" --max-time 10 2>/dev/null || echo '{}')

if echo "$result_response" | jq -e '.segments | type == "array"' > /dev/null 2>&1; then
  segment_count=$(echo "$result_response" | jq '.segments | length')
  pass "result has $segment_count segments"
else
  fail "result missing segments array"
fi

if echo "$result_response" | jq -e '.text | type == "string"' > /dev/null 2>&1; then
  text_length=$(echo "$result_response" | jq -r '.text' | wc -c)
  pass "result has text ($text_length chars)"
else
  fail "result missing text field"
fi

# ─── Phase 4: Admin Dashboard Reachability ──────────────────────────

echo ""
echo "=== Phase 4: Admin Dashboard ==="
echo ""

jobs_list=$(curl -s "$ADMIN_URL/api/trpc/jobs.list" --max-time 5 2>/dev/null || echo '{}')
if echo "$jobs_list" | jq -e '.result.data' > /dev/null 2>&1; then
  pass "admin jobs.list returns data"
else
  fail "admin jobs.list unreachable or empty"
fi

# ─── Summary ────────────────────────────────────────────────────────

echo ""
echo "========================================"
echo "  Smoke Test Results"
echo "========================================"
echo -e "  ${GREEN}Passed: $pass_count${NC}"
echo -e "  ${RED}Failed: $fail_count${NC}"
echo "========================================"
echo ""

if [ "$fail_count" -gt 0 ]; then
  exit 1
fi
