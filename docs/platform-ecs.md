# ECS deployment placement

The platform's ECS task definitions must place CPU work on ARM64 (Graviton/Fargate) and
GPU work on x86_64 EC2. Fargate supports ARM64 but has no GPUs; GPU model services need
EC2 GPU capacity (for example `g6`, `g6e`, or `p5`) and are x86_64 only.

| Workload | Images | ECS `runtimePlatform.cpuArchitecture` | Capacity |
|---|---|---|---|
| API, live, worker, migrations | `sap-server` | `ARM64` | Fargate on demand/Spot or Graviton EC2 |
| CPU ASR | `onnx-whisper`, `onnx-parakeet` | `ARM64` | Fargate or Graviton EC2 |
| CPU diarization/embeddings | `onnx-diarization` | `ARM64` | Fargate or Graviton EC2 |
| GPU ASR | `sap-server-gpu` | `X86_64` | EC2 GPU (`g6`, `g6e`, `p5`) |
| GPU TTS | `vllm-qwen3-tts`, `torch-chatterbox` | `X86_64` | EC2 GPU (`g6`, `g6e`, `p5`) |

ARM64 Fargate tasks must declare `"operatingSystemFamily": "LINUX"` and
`"cpuArchitecture": "ARM64"` in `runtimePlatform`. The same applies to the ARM64 CPU
model task definitions. Example CPU task definition fragment:

```json
{
  "family": "sap-server",
  "requiresCompatibilities": ["FARGATE"],
  "networkMode": "awsvpc",
  "cpu": "1024",
  "memory": "2048",
  "runtimePlatform": {
    "cpuArchitecture": "ARM64",
    "operatingSystemFamily": "LINUX"
  },
  "executionRoleArn": "arn:aws:iam::123456789012:role/sap-execution",
  "taskRoleArn": "arn:aws:iam::123456789012:role/sap-platform",
  "containerDefinitions": [
    {
      "name": "sap-server",
      "image": "ghcr.io/<owner>/sap-server:<tag>",
      "essential": true,
      "portMappings": [{"containerPort": 8080, "protocol": "tcp"}],
      "environment": [{"name": "SAP_ROLES", "value": "api"}],
      "healthCheck": {
        "command": ["CMD-SHELL", "curl -fsS http://127.0.0.1:8080/health || exit 1"],
        "interval": 10,
        "timeout": 3,
        "retries": 5,
        "startPeriod": 15
      }
    }
  ]
}
```

Use the same `ARM64` `runtimePlatform` for `onnx-whisper`, `onnx-parakeet`, and
`onnx-diarization` task definitions (with their model volumes mounted at `/models`).
GPU tasks run on EC2 x86_64 capacity with an ECS GPU-optimized AMI and request a GPU with
`resourceRequirements`; example GPU task definition fragment:

```json
{
  "family": "sap-gpu-model",
  "requiresCompatibilities": ["EC2"],
  "networkMode": "awsvpc",
  "runtimePlatform": {
    "cpuArchitecture": "X86_64",
    "operatingSystemFamily": "LINUX"
  },
  "executionRoleArn": "arn:aws:iam::123456789012:role/sap-execution",
  "taskRoleArn": "arn:aws:iam::123456789012:role/sap-platform",
  "containerDefinitions": [
    {
      "name": "vllm-qwen3-tts",
      "image": "ghcr.io/<owner>/vllm-qwen3-tts:<tag>",
      "essential": true,
      "resourceRequirements": [{"type": "GPU", "value": "1"}],
      "portMappings": [{"containerPort": 8000, "protocol": "tcp"}],
      "healthCheck": {
        "command": ["CMD-SHELL", "curl -fsS http://127.0.0.1:8000/health || exit 1"],
        "interval": 30,
        "timeout": 10,
        "retries": 3
      }
    }
  ]
}
```

Do not schedule `sap-server`, CPU ONNX services, or GPU model services on the wrong
architecture: the GPU images are amd64-only, while the CPU images are multi-arch and
default to ARM64 in the Helm chart. Check the `CPU detected` startup log line to confirm
which Graviton generation a task received.
