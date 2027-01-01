# Discoveries — issue #146 deployment third review fixes

- **Shared `sapConfig` render coverage**: `scripts/check-helm-chart.sh` now renders a
  `gpuWorker.enabled=true` install backed only by `sapConfig` (no GPU-worker-specific
  ConfigMap) and asserts the GPU worker Deployment, `SAP_CONFIG` path, custom shared
  mount path, and mounted `sap-config` volume. Previously only the EKS example's
  gpuWorker-specific ConfigMap and the misconfiguration failure were rendered.
