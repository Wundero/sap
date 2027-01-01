#!/usr/bin/env bash
# Lint and render the SAP Helm chart, asserting deployment, GPU, migration,
# probe, and private model-network invariants without a cluster.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHART="$ROOT/charts/sap"
HELM="${HELM:-helm}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

"$HELM" lint "$CHART"
"$HELM" lint "$CHART" -f "$CHART/examples/eks-values.yaml"
"$HELM" template sap "$CHART" > "$TMP/default.yaml"
"$HELM" template sap "$CHART" -f "$CHART/examples/eks-values.yaml" > "$TMP/eks.yaml"
"$HELM" template sap "$CHART" --is-upgrade > "$TMP/upgrade.yaml"
"$HELM" template sap "$CHART" --set audio.persistence.enabled=true > "$TMP/audio-pvc.yaml"
"$HELM" template sap "$CHART" --set modelServices.onnx-whisper.gpu.enabled=true > "$TMP/onnx-gpu.yaml"

fail() {
  echo "check-helm-chart: $*" >&2
  exit 1
}

for component in api worker; do
  grep -q "app.kubernetes.io/component: $component" "$TMP/default.yaml" \
    || fail "missing $component component"
done
if grep -q 'app.kubernetes.io/component: gpu-worker' "$TMP/default.yaml"; then
  fail "default chart must not deploy gpuWorker without GPU pipeline config"
fi
if "$HELM" template sap "$CHART" --set gpuWorker.enabled=true >"$TMP/gpu-misconfigured.yaml" 2>"$TMP/gpu-misconfigured.err"; then
  fail "enabling gpuWorker without config must fail render clearly"
fi
grep -q 'requires gpuWorker.config' "$TMP/gpu-misconfigured.err" \
  || fail "gpuWorker misconfiguration error is not clear"
grep -q 'app.kubernetes.io/component: gpu-worker' "$TMP/eks.yaml" \
  || fail "EKS example gpuWorker deployment missing"

grep -q 'value: "api,live"' "$TMP/default.yaml" || fail "default API role should include live"
grep -q 'value: "recordings,correction"' "$TMP/default.yaml" || fail "default worker should run recordings and correction"
grep -q 'SAP_HEALTH_BIND' "$TMP/default.yaml" || fail "worker metrics health bind missing"

cat >"$TMP/role-scaling.yaml" <<'YAML'
live:
  enabled: true
  autoscaling:
    enabled: true
    metrics:
      - type: External
        external:
          metric:
            name: sap_live_active_sessions
          target:
            type: AverageValue
            averageValue: "1"
correction:
  enabled: true
  autoscaling:
    enabled: true
worker:
  queues:
    - premium
  autoscaling:
    enabled: true
keda:
  enabled: true
  prometheusAddress: http://prometheus:9090
YAML
"$HELM" template sap "$CHART" -f "$TMP/role-scaling.yaml" > "$TMP/roles.yaml"
for component in live correction; do
  grep -q "app.kubernetes.io/component: $component" "$TMP/roles.yaml" \
    || fail "enabled $component deployment missing"
done
grep -q 'value: "api-only"' "$TMP/roles.yaml" || fail "API role should drop live when live.enabled=true"
grep -q 'value: "live"' "$TMP/roles.yaml" || fail "live role env missing"
grep -q 'value: "correction"' "$TMP/roles.yaml" || fail "correction role env missing"
grep -q 'value: "recordings"' "$TMP/roles.yaml" || fail "recordings role env missing"
grep -q 'name: sap-live' "$TMP/roles.yaml" || fail "live Service missing"
grep -q 'kind: ScaledObject' "$TMP/roles.yaml" || fail "KEDA ScaledObjects missing"
grep -q 'minReplicaCount: 0' "$TMP/roles.yaml" || fail "recordings scale-to-zero missing"
grep -q 'sap_work_outstanding' "$TMP/roles.yaml" || fail "recordings queue scaling signal missing"
grep -q 'sap_correction_pending' "$TMP/roles.yaml" || fail "correction scaling signal missing"
grep -q 'sap_live_active_sessions' "$TMP/roles.yaml" || fail "live scaling signal missing"
grep -q 'name: sap_live_active_sessions' "$TMP/roles.yaml" || fail "live HPA custom metric missing"
grep -q '(max(sap_work_outstanding{queue="premium"}) or vector(0))' "$TMP/roles.yaml" \
  || fail "KEDA query must derive configured queue names with absent-series fallback"
grep -q '(max(sap_work_outstanding{queue="recordings"}) or vector(0))' "$TMP/roles.yaml" \
  || fail "KEDA query must include recordings queue with absent-series fallback"
grep -q '(max(sap_work_outstanding{queue="live-final"}) or vector(0))' "$TMP/roles.yaml" \
  || fail "KEDA query must include live-final queue with absent-series fallback"
if grep -q 'sum(sap_work_outstanding' "$TMP/roles.yaml"; then
  fail "KEDA queue query must not sum global DB gauges across pods"
fi
"$HELM" template sap "$CHART" -f "$TMP/role-scaling.yaml" --set correction.enabled=false --set keda.enabled=true --set keda.prometheusAddress=http://prometheus:9090 > "$TMP/roles-default-correction.yaml"
grep -q 'metricName: sap_correction_windows' "$TMP/roles-default-correction.yaml" \
  || fail "worker ScaledObject must include correction trigger when worker runs correction"
"$HELM" template sap "$CHART" --set live.maxSessions=0 --set correction.maxPending=0 --set correction.maxAgeMs=0 > "$TMP/zero-limits.yaml"
grep -q 'value: "0"' "$TMP/zero-limits.yaml" \
  || fail "zero scheduling limits must render literally instead of falling back to defaults"
[ "$(grep -c 'value: "0"' "$TMP/zero-limits.yaml")" -ge 3 ] \
  || fail "live maxSessions, correction maxPending, and maxAgeMs zero values must be preserved"
"$HELM" template sap "$CHART" -f "$CHART/examples/eks-values.yaml" --set keda.enabled=true --set keda.prometheusAddress=http://prometheus:9090 --set gpuWorker.roles=recordings\\,correction > "$TMP/gpu-keda.yaml"
grep -q 'metricName: sap_gpu_correction_windows' "$TMP/gpu-keda.yaml" \
  || fail "gpuWorker ScaledObject must include correction trigger for recording+correction roles"
grep -q '(max(sap_work_outstanding{queue="gpu"}) or vector(0))' "$TMP/gpu-keda.yaml" \
  || fail "gpuWorker KEDA query must derive configured queues"
"$HELM" template sap "$CHART" --set worker.queues[0]=premium > "$TMP/worker-queues.yaml"
grep -q 'value: "premium,recordings,live-final"' "$TMP/worker-queues.yaml" \
  || fail "legacy worker.queues must be expanded with recordings/live-final"
grep -q 'value: "gpu,recordings,live-final"' "$TMP/eks.yaml" \
  || fail "gpuWorker queues missing standard recordings queues"

cat >"$TMP/shared-sap-config.yaml" <<'YAML'
gpuWorker:
  enabled: true
sapConfig:
  create: true
  mountPath: /etc/sap-shared
  toml: |
    [models]
    manifest_dir = "/models/manifests"
    cache_dir = "/var/lib/sap/models"

    [pipeline]
    asr = [{ model = "qwen3-asr", weight = 1.0 }]
YAML
"$HELM" template sap "$CHART" -f "$TMP/shared-sap-config.yaml" >"$TMP/shared-sap-config.out.yaml"
awk 'BEGIN { RS = "---" } /kind: Deployment/ && /app.kubernetes.io\/component: gpu-worker/ { print }' \
  "$TMP/shared-sap-config.out.yaml" >"$TMP/shared-gpu-worker.yaml"
grep -q 'app.kubernetes.io/component: gpu-worker' "$TMP/shared-gpu-worker.yaml" \
  || fail "gpuWorker should deploy when sharing sapConfig"
grep -q 'value: "/etc/sap-shared/sap.toml"' "$TMP/shared-gpu-worker.yaml" \
  || fail "gpuWorker shared sapConfig SAP_CONFIG path missing"
grep -q 'mountPath: "/etc/sap-shared"' "$TMP/shared-gpu-worker.yaml" \
  || fail "gpuWorker shared sapConfig mount path missing"
grep -q 'name: sap-config$' "$TMP/shared-gpu-worker.yaml" \
  || fail "gpuWorker shared sapConfig volume/configmap missing"

for model in onnx-whisper onnx-parakeet onnx-diarization vllm-qwen3-tts torch-chatterbox; do
  grep -q "sap/model: $model" "$TMP/default.yaml" || fail "missing model $model"
  grep -q "name: sap-$model" "$TMP/default.yaml" || fail "missing resources for model $model"
done

[ "$(grep -c '^kind: NetworkPolicy' "$TMP/default.yaml")" -eq 5 ] \
  || fail "expected one NetworkPolicy per model service"
grep -q 'app.kubernetes.io/component: model' "$TMP/default.yaml" \
  || fail "model network policy selector missing"
grep -q 'operator: In' "$TMP/default.yaml" || fail "model policy missing api/worker peer selector"
grep -q 'path: /ready' "$TMP/default.yaml" || fail "API readiness probe path missing"
grep -q 'args:' "$TMP/default.yaml" || fail "migration job missing args"
grep -q -- '- migrate' "$TMP/default.yaml" || fail "migration job missing migrate command"
grep -q 'pre-install,pre-upgrade' "$TMP/default.yaml" \
  || fail "migration job missing pre-install/pre-upgrade hook"
[ "$(grep -c 'nvidia.com/gpu: 1' "$TMP/default.yaml")" -ge 4 ] \
  || fail "expected GPU resource requests/limits for default GPU TTS services"
[ "$(grep -c 'nvidia.com/gpu: 1' "$TMP/eks.yaml")" -ge 6 ] \
  || fail "expected GPU resource requests/limits for GPU worker and GPU model services"
grep -q 'SAP_HEALTH_BIND' "$TMP/eks.yaml" || fail "GPU worker health bind missing"
[ "$(grep -c 'kubernetes.io/arch: arm64' "$TMP/default.yaml")" -eq 6 ] \
  || fail "expected CPU workloads to default to arm64 (API, worker, migration, 3 CPU models)"
[ "$(grep -c 'kubernetes.io/arch: amd64' "$TMP/default.yaml")" -eq 2 ] \
  || fail "expected GPU model services to default to amd64"
[ "$(grep -c 'kubernetes.io/arch: arm64' "$TMP/eks.yaml")" -eq 6 ] \
  || fail "expected EKS example CPU workloads to keep arm64 placement"
[ "$(grep -c 'kubernetes.io/arch: amd64' "$TMP/eks.yaml")" -eq 3 ] \
  || fail "expected EKS example GPU workloads to keep amd64 placement"
[ "$(grep -c 'kubernetes.io/arch: arm64' "$TMP/onnx-gpu.yaml")" -eq 5 ] \
  || fail "expected GPU-enabled onnx-whisper to leave only 5 arm64 workloads"
[ "$(grep -c 'kubernetes.io/arch: amd64' "$TMP/onnx-gpu.yaml")" -eq 3 ] \
  || fail "expected GPU-enabled onnx-whisper to select amd64"
awk 'BEGIN { RS="---" } /kind: Deployment/ && /name: sap-onnx-whisper/ { print }' "$TMP/onnx-gpu.yaml" \
  | grep -q 'kubernetes.io/arch: amd64' \
  || fail "GPU-enabled onnx-whisper must select amd64"
[ "$(grep -c 'type: ClusterIP' "$TMP/default.yaml")" -ge 6 ] \
  || fail "expected ClusterIP services for API and model services"
if grep -q 'type: LoadBalancer' "$TMP/default.yaml"; then
  fail "model/API services must not default to LoadBalancer"
fi
grep -q 'eks.amazonaws.com/role-arn' "$TMP/eks.yaml" || fail "EKS example missing IRSA annotation"
grep -q 'claimName: sap-models' "$TMP/eks.yaml" || fail "EKS example missing shared model PVC"
grep -q 'alb.ingress.kubernetes.io/healthcheck-path: /ready' "$TMP/eks.yaml" \
  || fail "EKS example ALB healthcheck path missing"
grep -q 'name: sap-config$' "$TMP/eks.yaml" || fail "EKS example ConfigMap missing"
grep -q 'name: sap-gpu-worker-config$' "$TMP/eks.yaml" || fail "EKS example GPU worker ConfigMap missing"
grep -q 'gpu-worker.toml' "$TMP/eks.yaml" || fail "GPU worker TOML config not rendered"
grep -q 'value: "/etc/sap/sap.toml"' "$TMP/eks.yaml" || fail "SAP_CONFIG not wired to mounted config"
[ "$(grep -c -- '- name: SAP_CONFIG$' "$TMP/eks.yaml")" -eq 3 ] \
  || fail "SAP_CONFIG must be set on API, worker, and GPU worker"
if grep -q -- '- name: SAP_CONFIG$' "$TMP/default.yaml"; then
  fail "SAP_CONFIG should be unset when no ConfigMap is configured"
fi
grep -q 'helm.sh/resource-policy": keep' "$TMP/audio-pvc.yaml" \
  || fail "chart-created audio PVC is not kept on uninstall"
grep -q 'name: sap-migrate-secrets' "$TMP/default.yaml" \
  || fail "migration hook Secret missing"
grep -q '"helm.sh/hook-weight": "-10"' "$TMP/default.yaml" \
  || fail "migration hook Secret must run before the migration Job"
awk '/kind: Job/ { job = 1 } job && /- name: DATABASE_URL/ { getline; getline; if ($0 !~ /secretKeyRef:/) exit 1 }' \
  "$TMP/default.yaml" || fail "migration Job must reference DATABASE_URL via secretKeyRef"
grep -q 'pre-install,pre-upgrade' "$TMP/upgrade.yaml" \
  || fail "upgrade hook missing from rendered upgrade manifests"

echo "check-helm-chart: OK"
