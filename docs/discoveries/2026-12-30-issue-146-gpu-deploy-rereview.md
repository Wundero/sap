# Discoveries — issue #146 deployment re-review fixes

- **Shared sapConfig mounting**: `deployment-gpu-worker.yaml` now falls back to
  mounting the shared `sapConfig` ConfigMap at `sapConfig.mountPath` when no
  `gpuWorker.config` exists, matching the `SAP_CONFIG=/etc/sap/sap.toml` env already
  emitted by `_helpers.tpl`. `check-helm-chart.sh` renders a gpuWorker-only
  sapConfig-backed install and asserts ConfigMap, `SAP_CONFIG`, mount path, and volume.
- **Docs stale references**: `eval/baselines/README.md` no longer invokes deleted
  `qwen3` in `models.docker.json`; `docs/platform-kubernetes.md` shows
  `gpuWorker.enabled: true` for the enabled example; `docs/platform-configuration.md`
  documents that `/metrics` is public like `/health`/`/ready` (including model
  metadata/restart/crash counters) and should be network-restricted if needed.
