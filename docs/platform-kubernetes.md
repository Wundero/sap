# Kubernetes and EKS deployment

The Helm chart in [`charts/sap`](../charts/sap) deploys the platform as separate
workloads on any Kubernetes cluster, with EKS/Karpenter examples included. It deploys:

- `api` — the public HTTP/WebSocket `sap-server` process (`SAP_ROLES=api,live` by
  default; set `live.enabled=true` to move live out into its own Deployment/Service with
  `SAP_ROLES=api-only` on API and `SAP_ROLES=live` on the live pods).
- `live` — optional separate live transcription role (`live.enabled=true`,
  `<release>-live` ClusterIP Service, `SAP_LIVE_MAX_SESSIONS` limit, and scaling signal).
  Route live WebSocket traffic to that Service (for example a dedicated Ingress rule or
  the gateway added by #152) so live processing stays out of API pods.
- `worker` — the recordings/final-pass `sap-server` process (`SAP_ROLES=recordings` when
  `correction.enabled=true`, otherwise `recordings,correction`). Exposes `/metrics` on
  `worker.healthPort` (default 8081 via `SAP_HEALTH_BIND`).
- `correction` — optional separate rolling-correction role (`correction.enabled=true`,
  own Deployment, `/metrics`, and correction-window scaling signal).
- `gpu-worker` — one shared Rust GPU speech worker per machine
  (`sap-server-gpu`, x86-only, GPU request 1), disabled by default and enabled only
  after configuring `gpuWorker.config`/`sapConfig` `[pipeline]` and mounting model
  manifests/GGUF weights. When enabled it runs every configured `transcribe_cpp` model
  in a crash-isolated child process with `/ready` and `/metrics` probes on its health
  port; jobs for it use the `gpu` queue by default. Enabling it without a config fails
  chart rendering with a clear error.
- Five independent model services (`onnx-whisper`, `onnx-parakeet`,
  `onnx-diarization`, `vllm-qwen3-tts`, `torch-chatterbox`).

Each component has its own Deployment, replica count, resources, image, env, probes,
and optional HorizontalPodAutoscaler. Model services are only exposed through
ClusterIP Services. Postgres and S3/SeaweedFS are external dependencies configured
through values or a TOML config mounted from a ConfigMap/Secret.

## Install

Build and push the images to your registry (the Compose stack shows the Dockerfiles),
create a model-weights PVC if you use model services, then install the chart:

```bash
helm lint charts/sap
helm upgrade --install sap charts/sap \
  --namespace sap --create-namespace \
  -f charts/sap/examples/eks-values.yaml
```

The chart's default secret values are placeholders. Supply real credentials through
`secrets.data` (simple installs) or, preferably, `secrets.existingSecret` with the keys
`database-url`, `worker-key`, `internal-token`, and `webhook-encryption-key` (key names
are configurable under `secrets.keys`). Optional keys for email are
`email-encryption-key` and `smtp-password`; email delivery remains off unless you add
`[email]` to `sapConfig` or set the `SAP_EMAIL_*` environment variables explicitly. A worker only starts once `worker-key` is an
active credential from `POST /v1/admin/worker-keys`.

Bootstrap the first sysadmin key once against the installed API:

```bash
kubectl -n sap exec -it deploy/sap-api -- \
  env SAP_BOOTSTRAP_CONFIRM=1 sap bootstrap-sysadmin
```

The same binary can be run as a one-off migration or bootstrap job. Use
`SAP_CONFIG`/`sapConfig` for file-only configuration such as S3 destinations:

```toml
[audio]
default_destination = "archive"

[audio.destinations.archive]
type = "s3"
endpoint = "https://s3.us-east-1.amazonaws.com"
bucket = "sap-audio-us-east-1"
region = "us-east-1"
# Omit access_key_id/secret_access_key to use the AWS workload identity chain.
```

## Separately scaled roles

`api`, `live`, `correction`, `worker`, and `gpuWorker` have independent replica counts;
model services have their own `replicaCount` under `modelServices.<name>`. Optional HPA
blocks exist for each role and accept an optional `autoscaling.metrics` list (default
CPU utilization), for example a custom metric based on `sap_live_active_sessions`:

```yaml
api:
  replicaCount: 2
  autoscaling:
    enabled: true
    minReplicas: 2
    maxReplicas: 10
    targetCPUUtilizationPercentage: 70
live:
  enabled: true
  maxSessions: 64
  autoscaling:
    enabled: true
    minReplicas: 1
    maxReplicas: 10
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
worker:
  replicaCount: 3
  concurrency: 2
```

For per-role signals and recordings scale-to-zero, enable KEDA ScaledObjects (KEDA must
be installed in the cluster and Prometheus must scrape the role `/metrics` endpoints):

```yaml
keda:
  enabled: true
  prometheusAddress: http://prometheus-server.monitoring.svc:9090
worker:
  scaleToZero: true
gpuWorker:
  scaleToZero: true
```

The ScaledObjects scale `live` on `sum(sap_live_active_sessions)`, `correction` on
`(max(sap_correction_pending) or vector(0)) + (max(sap_correction_running) or vector(0))`,
and `worker`/`gpuWorker` on a sum of per-queue
`(max(sap_work_outstanding{queue="..."}) or vector(0))` terms generated from the
configured effective queues (legacy `worker.queues` / `gpuWorker.queues` are expanded
with `recordings`/`live-final`; defaults are `recordings,live-final,default` for the
worker and `gpu,recordings,live-final` for the GPU worker). Each term falls back to zero
independently so a queue with no series does not zero the whole sum. Queue and correction
gauges read shared Postgres state and are exposed by every `/metrics` endpoint, so `max`
avoids multiplying them across scraped pods; `or vector(0)` handles scale-from-zero when
no pod exists. When the worker (or GPU worker) also runs correction, its ScaledObject
includes a second correction-window trigger. Every role deployment adds default
`prometheus.io/scrape=true`, `prometheus.io/path=/metrics`, and port annotations (merged
with `podAnnotations`) so the always-running API and the other roles provide a consistent
scrape source; adjust annotations if you use a PodMonitor instead. Recordings workers use
`minReplicaCount: 0` when `scaleToZero` is true, so they can scale to zero when no
recordings are pending or running. Metrics names and limits are listed in
[queues-and-retention.md](queues-and-retention.md).

Workers can also be scaled by increasing `worker.concurrency` inside each pod. Model
services scale by replicas (one GPU per replica by default); set
`modelServices.<name>.gpu.count` when a pod needs multiple GPUs or `gpu.enabled: false`
for CPU-only pools. The API and worker must see the same audio store: prefer S3 via
`sapConfig`, or enable `audio.persistence` with a ReadWriteMany PVC (for example EFS).
A chart-created audio PVC carries `helm.sh/resource-policy: keep`, so `helm uninstall`
leaves the PVC and stored audio intact; delete the PVC manually when the data is no
longer needed.

## Database migrations with several replicas

The chart runs `sap migrate` as a `pre-install,pre-upgrade` Helm hook Job before
rolling out the API and worker. The job uses `backoffLimit`, a deadline, and
`hook-delete-policy: before-hook-creation,hook-succeeded`; override its image with
`migrations.image` if needed.

Both safety layers are enabled by default:

1. The hook applies migrations once before a Helm rollout.
2. API and worker processes still apply embedded migrations on startup unless
   `migrations.runOnStart=false` (or `SAP_MIGRATE_ON_START=false`). `sqlx`'s Postgres
   migrator takes a database advisory lock, checks `_sqlx_migrations`, and applies
   each migration transactionally, so concurrent replicas serialize instead of
   duplicating work. `Store::connect_without_migrations` supports the skip path.

When using GitOps/`kubectl apply` without Helm hooks, leave `migrations.runOnStart=true`
or run `sap migrate` as a Job before updating Deployments. Keep migrations
backward-compatible during rolling updates: old pods may run briefly beside the new
schema.

## Secrets and workload identity

`secrets.create=true` creates a Secret from `secrets.data`; setting
`secrets.existingSecret` uses a pre-created Secret instead (recommended with External
Secrets Operator/Secrets Manager). Empty optional values are omitted from the created
Secret so their env vars remain unset rather than set to an empty string (the webhook
encryption key must be 64 hex characters when set). The pre-install/pre-upgrade
migration hook reads `DATABASE_URL` from a secretKeyRef; when the chart creates the
Secret it also creates a short-lived hook Secret at hook-weight `-10` so the hook can
run before regular resources exist, and deletes it after success.

For AWS access from S3 destinations, configure a shared ServiceAccount:

```yaml
serviceAccount:
  create: true
  name: sap-platform
  annotations:
    # EKS IRSA:
    eks.amazonaws.com/role-arn: arn:aws:iam::123456789012:role/sap-platform
```

With IRSA, EKS injects `AWS_ROLE_ARN` and `AWS_WEB_IDENTITY_TOKEN_FILE` and the
`object_store` S3 credential chain uses those credentials. With EKS Pod Identity,
remove the annotation and create a Pod Identity association for the ServiceAccount;
use `serviceAccount.annotations` for any provider-specific annotations. Static keys,
`AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`, or `AWS_WEB_IDENTITY_TOKEN_FILE` can be
set through `api.env`/`worker.env` or `extraEnv` if you do not use workload identity.
For secret-manager webhook keys, set `SAP_WEBHOOK_ENCRYPTION_KEY_FILE`/`_COMMAND`
through `env`/`extraEnv` instead of the inline key. For SES email, grant only the
worker ServiceAccount/role the minimal `ses:SendEmail` policy from
[email.md](email.md) and set `configuration_set` plus `notification_topic_arn` in
`[email.ses]`; the API role does not need SES permission. For SMTP, provide the
password through a mounted secret file or command (re-read per send for rotation)
rather than a static Secret env value, and configure STARTTLS or implicit TLS. The
SNS HTTPS notification subscription targets `POST /v1/email/ses/notifications`.

Probes are fully configurable as Kubernetes probe objects:

```yaml
api:
  livenessProbe:
    httpGet: {path: /health, port: http}
  readinessProbe:
    httpGet: {path: /ready, port: http}
gpuWorker:
  startupProbe:
    httpGet: {path: /ready, port: health}
    periodSeconds: 5
    failureThreshold: 60
```

API readiness uses `/ready`, which becomes `503` immediately on SIGTERM while liveness
stays `/health`; `shutdown.timeoutSeconds` (default 25) matches the server drain grace
and `terminationGracePeriodSeconds` defaults to 45 to cover drain plus release work.
Worker, correction, and GPU worker pods expose `SAP_HEALTH_BIND` on their health port
(worker/correction `healthPort`, GPU worker `gpuWorker.healthPort`) so `/metrics` is
available for scraping and scaling; they drain on SIGTERM. The GPU worker `/ready` also
reflects the GPU child circuit breaker, and its `/metrics` exposes per-model readiness
plus restart/crash counters alongside the scheduling metrics. When clustering is enabled an open circuit sets
the node draining so placement and session routing move to healthy nodes.

## CPU and GPU scheduling with Karpenter on EKS

The chart defaults CPU workloads to ARM/Graviton and GPU workloads to x86:

- `api`, `worker`, the migration hook, and the CPU model services (`onnx-whisper`,
  `onnx-parakeet`, `onnx-diarization`) set
  `nodeSelector: {kubernetes.io/arch: arm64}`.
- The GPU worker (`gpuWorker`) and GPU TTS model services (`vllm-qwen3-tts`,
  `torch-chatterbox`) set `nodeSelector: {kubernetes.io/arch: amd64}`. They also request
  `nvidia.com/gpu` in both requests and limits (`gpu.enabled: true`, `gpu.count: 1`) and
  tolerate the common `nvidia.com/gpu:NoSchedule` taint. They support `nodeSelector`,
  `affinity`, `topologySpreadConstraints`, `runtimeClassName`, and `priorityClassName`.

All selectors are overridable per component; on an x86-only cluster set the CPU
components' `nodeSelector` to `kubernetes.io/arch: amd64` (or `nodeSelector: null` to
remove the chart default). CPU images are multi-arch, so CPU workloads can move to arm64
nodes without rebuilding; GPU images remain amd64-only. CPU services log a `CPU detected`
line with the architecture, CPU model, and detected features at startup, which is useful
when autoscaling places pods on nodes with different Graviton generations.

Install the NVIDIA device plugin (or NVIDIA GPU Operator) on EKS and use the
Karpenter AL2023 NVIDIA-compatible AMIs. Example Karpenter v1 resources for the x86 GPU
pool and an ARM CPU pool:

```yaml
apiVersion: karpenter.k8s.aws/v1
kind: EC2NodeClass
metadata:
  name: sap-gpu
spec:
  amiFamily: AL2023
  role: KarpenterNodeRole-sap
  subnetSelectorTerms:
    - tags:
        karpenter.sh/discovery: sap-cluster
  securityGroupSelectorTerms:
    - tags:
        karpenter.sh/discovery: sap-cluster
  blockDeviceMappings:
    - deviceName: /dev/xvda
      ebs:
        volumeSize: 100Gi
        volumeType: gp3
---
apiVersion: karpenter.sh/v1
kind: NodePool
metadata:
  name: sap-gpu
spec:
  disruption:
    consolidationPolicy: WhenEmptyOrUnderutilized
    consolidateAfter: 1m
  template:
    spec:
      nodeClassRef:
        group: karpenter.k8s.aws
        kind: EC2NodeClass
        name: sap-gpu
      taints:
        - key: nvidia.com/gpu
          value: "true"
          effect: NoSchedule
      requirements:
        - key: kubernetes.io/arch
          operator: In
          values: ["amd64"]
        - key: karpenter.k8s.aws/instance-gpu-count
          operator: Gt
          values: ["0"]
        - key: karpenter.k8s.aws/instance-gpu-manufacturer
          operator: In
          values: ["nvidia"]
        - key: karpenter.sh/capacity-type
          operator: In
          values: ["on-demand", "spot"]
        - key: karpenter.k8s.aws/instance-family
          operator: In
          values: ["g5", "g6", "g6e", "p5"]
---
apiVersion: karpenter.sh/v1
kind: NodePool
metadata:
  name: sap-cpu
spec:
  disruption:
    consolidationPolicy: WhenEmptyOrUnderutilized
    consolidateAfter: 1m
  template:
    spec:
      nodeClassRef:
        group: karpenter.k8s.aws
        kind: EC2NodeClass
        name: sap-cpu
      requirements:
        - key: kubernetes.io/arch
          operator: In
          values: ["arm64"]
        - key: karpenter.k8s.aws/instance-family
          operator: In
          values: ["c8g", "c9g", "m8g", "r8g"]
        - key: karpenter.sh/capacity-type
          operator: In
          values: ["on-demand", "spot"]
```

Define a matching `sap-cpu` `EC2NodeClass` like `sap-gpu` (use a standard AL2023 AMI,
not an NVIDIA one). Adjust subnet/security-group discovery tags, IAM role, AMI family,
and instance families for your account. GPU pods tolerate the taint by default; if your
NodePool uses a different taint, set `tolerations` on each GPU model service and
`gpuWorker`. Model images do not bake weights in; mount a shared
`modelServiceDefaults.volumes`/`volumeMounts` PVC (EFS or an initialized EBS volume) at
`/models`, with the same layout as `docker/models`, on both model service pods and the
GPU worker. Give the GPU worker its own manifest/pipeline config (`gpuWorker.config`,
mounted as `gpu-worker.toml`) so CPU API/worker pods do not load GPU models:

```yaml
modelServiceDefaults:
  volumeMounts:
    - name: models
      mountPath: /models
      readOnly: true
  volumes:
    - name: models
      persistentVolumeClaim:
        claimName: sap-models
gpuWorker:
  enabled: true
  image:
    repository: 123456789012.dkr.ecr.us-east-1.amazonaws.com/sap-server-gpu
  config:
    create: true
    toml: |
      [gpu_worker]
      backend = "cuda"
      gpu_memory_mb = 24576
      [models]
      manifest_dir = "/models/manifests"
      cache_dir = "/var/lib/sap/models"
      [models.s3]
      endpoint = "https://s3.us-east-1.amazonaws.com"
      bucket = "sap-models-123456789012-us-east-1"
      region = "us-east-1"
      [pipeline]
      asr = [{ model = "qwen3-asr", weight = 1.0 }]
  volumeMounts:
    - name: models
      mountPath: /models
      readOnly: true
  volumes:
    - name: models
      persistentVolumeClaim:
        claimName: sap-models
```

## Network policy and private model services

Every enabled model service is a `ClusterIP` Service with a NetworkPolicy that only
allows ingress on the model port from pods in the same release with component label
`api` or `worker`. There is no model Ingress template and no public exposure path.
Enable a CNI that enforces NetworkPolicy (for example the EKS VPC CNI network policy
controller or Cilium); otherwise policies are rendered but not enforced. Some CNIs
also subject kubelet HTTP probes to policy: if model probes time out, add the node
CIDR or monitoring namespace with `networkPolicy.modelExtraIngress`, and keep
`SAP_INTERNAL_TOKEN` set for defense in depth.

The API Service is `ClusterIP` by default; enable `api.ingress` (for example with the
AWS Load Balancer Controller) when external access is required. WebSockets work over
the same Ingress; configure timeouts/idle annotations as needed for live streams.

## Validation and CI

`scripts/check-helm-chart.sh` runs `helm lint` and renders default, EKS example, and
upgrade manifests, asserting the separate workloads, `SAP_CONFIG` wiring, migration
hook, probes, GPU resources, ClusterIP model Services, and one NetworkPolicy per model
service. CI runs
that script and installs the chart on a kind cluster with a fresh Postgres, two API
replicas, and a pre-install migration hook, then checks `/ready` through the Service.
