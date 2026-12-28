# Discoveries — PR #83: feat(deploy): add Helm chart for EKS and Kubernetes

## Helm chart for Kubernetes/EKS (issue #41)

- **Migration locking is in sqlx 0.9**: the embedded `sqlx::migrate!` run takes a
  Postgres advisory lock from `sqlx-postgres` and checks `_sqlx_migrations`, so several
  API/worker replicas migrating on startup serialize safely. The chart adds a
  `sap migrate` subcommand and a `pre-install,pre-upgrade` hook Job, plus
  `SAP_MIGRATE_ON_START` (`Store::connect_without_migrations`) for deployments that
  want a dedicated migration step; startup migration remains available for GitOps and
  concurrent replicas (covered by `services/sap/tests/migrations.rs`).
- **Helm hook ordering vs. chart-created Secrets**: a `pre-install` hook Job cannot
  reference a Secret created by the same release because normal resources are applied
  after hooks. When the chart creates the Secret, the migration hook renders a separate
  hook Secret at weight `-10` (deleted after success) and reads `DATABASE_URL` via
  `secretKeyRef`; it never inlines the database URL in the Job pod spec. When
  `secrets.existingSecret` is configured the Job reads that Secret directly.
- **Mounted ConfigMaps are ignored unless `SAP_CONFIG` is set**: `sap-server` only loads
  TOML when `SAP_CONFIG` points at an existing file, so the chart must set `SAP_CONFIG`
  to the mounted `sap.toml` path for the API and worker; otherwise EKS S3 destinations
  silently fall back to local per-pod audio storage.
- **Empty webhook key env is an error, not "unset"**: `Store::connect` treats
  `SAP_WEBHOOK_ENCRYPTION_KEY=""` as an invalid 64-hex key. The chart therefore omits
  empty optional keys from its Secret and uses `optional: true` secret refs so unset
  keys leave the environment variables unset.
- **Model weights are not baked into images**: Kubernetes model pods need a shared
  volume mounted at `/models` (same layout as `docker/models`; EFS/ReadWriteMany PVC on
  EKS). GPU model values request `nvidia.com/gpu` in requests and limits and tolerate
  `nvidia.com/gpu:NoSchedule`; Karpenter GPU `EC2NodeClass`/`NodePool` settings are
  documented in `docs/platform-kubernetes.md`.
- **NetworkPolicy scope**: model Services are always `ClusterIP` and each model pod has
  an ingress NetworkPolicy allowing only same-release `api`/`worker` pods. Policy
  enforcement depends on the cluster CNI (EKS VPC CNI network policy or Cilium);
  `networkPolicy.modelExtraIngress` covers probe/monitoring exceptions.
