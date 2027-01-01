#!/usr/bin/env bash
# Additive check for the opt-in tenant panel Helm resources (issue #121).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHART="$ROOT/charts/sap"
HELM="${HELM:-helm}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

"$HELM" template sap "$CHART" > "$TMP/default.yaml"
"$HELM" template sap "$CHART" --set tenantPanel.enabled=true \
  --set tenantPanel.existingSecret=tenant-secret > "$TMP/tenant.yaml"
"$HELM" template sap "$CHART" --set tenantPanel.enabled=true \
  --set tenantPanel.existingSecret=tenant-secret \
  --set tenantPanel.ingress.enabled=true > "$TMP/tenant-ingress.yaml"

fail() {
  echo "check-tenant-chart: $*" >&2
  exit 1
}

grep -q 'app.kubernetes.io/component: tenant-panel' "$TMP/tenant.yaml" \
  || fail "tenant panel deployment/service missing when enabled"
grep -q 'name: sap-tenant-panel' "$TMP/tenant.yaml" || fail "tenant panel service missing"
grep -q 'type: ClusterIP' "$TMP/tenant.yaml" || fail "tenant panel service must default to ClusterIP"
if grep -q 'tenant-panel' "$TMP/default.yaml"; then
  fail "tenant panel must be off by default"
fi
if grep -q 'kind: Ingress' "$TMP/tenant.yaml"; then
  fail "tenant panel ingress must be off by default"
fi
grep -q 'kind: Ingress' "$TMP/tenant-ingress.yaml" \
  || fail "tenant panel ingress missing when explicitly enabled"
grep -q 'TENANT_DATABASE_URL' "$TMP/tenant.yaml" || fail "tenant panel database secret missing"
grep -q 'TENANT_ENCRYPTION_KEY' "$TMP/tenant.yaml" || fail "tenant panel encryption secret missing"
if grep -q 'SAP_ADMIN_CREDENTIAL' "$TMP/tenant.yaml"; then
  fail "tenant panel must not mount admin credentials"
fi
grep -q 'automountServiceAccountToken: false' "$TMP/tenant.yaml" \
  || fail "tenant panel must not mount a service account token"

echo "check-tenant-chart: OK"
