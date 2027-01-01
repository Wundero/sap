#!/usr/bin/env bash
# Additive check for the opt-in admin panel Helm resources (issue #119).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHART="$ROOT/charts/sap"
HELM="${HELM:-helm}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

"$HELM" template sap "$CHART" > "$TMP/default.yaml"
"$HELM" template sap "$CHART" --set adminPanel.enabled=true \
  --set adminPanel.existingSecret=admin-secret > "$TMP/admin.yaml"
"$HELM" template sap "$CHART" --set adminPanel.enabled=true \
  --set adminPanel.existingSecret=admin-secret \
  --set adminPanel.ingress.enabled=true > "$TMP/admin-ingress.yaml"

fail() {
  echo "check-admin-chart: $*" >&2
  exit 1
}

grep -q 'app.kubernetes.io/component: admin-panel' "$TMP/admin.yaml" \
  || fail "admin panel deployment/service missing when enabled"
grep -q 'name: sap-admin-panel' "$TMP/admin.yaml" || fail "admin panel service missing"
grep -q 'type: ClusterIP' "$TMP/admin.yaml" || fail "admin panel service must default to ClusterIP"
if grep -q 'admin-panel' "$TMP/default.yaml"; then
  fail "admin panel must be off by default"
fi
if grep -q 'kind: Ingress' "$TMP/admin.yaml"; then
  fail "admin panel ingress must be off by default"
fi
grep -q 'kind: Ingress' "$TMP/admin-ingress.yaml" \
  || fail "admin panel ingress missing when explicitly enabled"
grep -q 'ADMIN_DATABASE_URL' "$TMP/admin.yaml" || fail "admin panel database secret missing"
grep -q 'SAP_ADMIN_CREDENTIAL_OWNER' "$TMP/admin.yaml" || fail "role credential secret missing"
grep -q 'automountServiceAccountToken: false' "$TMP/admin.yaml" \
  || fail "admin panel must not mount a service account token"

echo "check-admin-chart: OK"
