{{- define "sap.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "sap.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- $name := default .Chart.Name .Values.nameOverride -}}
{{- if contains $name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "sap.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "sap.selectorLabels" -}}
app.kubernetes.io/name: {{ include "sap.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "sap.commonLabels" -}}
helm.sh/chart: {{ include "sap.chart" . }}
{{ include "sap.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- define "sap.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "sap.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{- define "sap.secretName" -}}
{{- if .Values.secrets.existingSecret -}}
{{- .Values.secrets.existingSecret -}}
{{- else -}}
{{- default (printf "%s-secrets" (include "sap.fullname" .)) .Values.secrets.name -}}
{{- end -}}
{{- end -}}

{{- define "sap.configMapName" -}}
{{- if .Values.sapConfig.existingConfigMap -}}
{{- .Values.sapConfig.existingConfigMap -}}
{{- else if and .Values.sapConfig.create .Values.sapConfig.toml -}}
{{- default (printf "%s-config" (include "sap.fullname" .)) .Values.sapConfig.name -}}
{{- end -}}
{{- end -}}

{{- define "sap.audioClaimName" -}}
{{- if .Values.audio.persistence.enabled -}}
{{- if .Values.audio.persistence.existingClaim -}}
{{- .Values.audio.persistence.existingClaim -}}
{{- else -}}
{{- printf "%s-audio" (include "sap.fullname" .) -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "sap.modelServiceName" -}}
{{- printf "%s-%s" (include "sap.fullname" .root) .name | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "sap.modelServiceUrl" -}}
{{- $svc := mergeOverwrite (deepCopy .root.Values.modelServiceDefaults) (deepCopy (index .root.Values.modelServices .name)) -}}
{{- printf "http://%s:%v" (include "sap.modelServiceName" (dict "root" .root "name" .name)) $svc.port -}}
{{- end -}}

{{- define "sap.apiEnvDefaults" -}}
SAP_ROLES: {{ if .Values.live.enabled }}"api-only"{{ else }}"api,live"{{ end }}
SAP_BIND: {{ printf "0.0.0.0:%v" .Values.api.port | quote }}
{{- if include "sap.configMapName" . }}
SAP_CONFIG: {{ printf "%s/sap.toml" .Values.sapConfig.mountPath | quote }}
{{- end }}
SAP_AUDIO_DIR: {{ .Values.audio.dir | quote }}
SAP_AUTH_MODE: "api_key"
SAP_LIVE_MAX_SESSIONS: {{ if kindIs "invalid" .Values.live.maxSessions }}"64"{{ else }}{{ .Values.live.maxSessions | toString | quote }}{{ end }}
SAP_LOG_FILTER: {{ .Values.logging.filter | quote }}
SAP_LOG_FORMAT: {{ .Values.logging.format | quote }}
SAP_SHUTDOWN_TIMEOUT_SECONDS: {{ .Values.shutdown.timeoutSeconds | toString | quote }}
SAP_MIGRATE_ON_START: {{ if .Values.migrations.runOnStart }}"true"{{ else if .Values.migrations.enabled }}"false"{{ else }}"true"{{ end }}
SAP_ASR_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-whisper") | quote }}
SAP_ASR_TERTIARY_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-parakeet") | quote }}
SAP_DIARIZATION_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-diarization") | quote }}
SAP_EMBEDDING_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-diarization") | quote }}
SAP_TTS_PRIMARY_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "vllm-qwen3-tts") | quote }}
SAP_TTS_FALLBACK_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "torch-chatterbox") | quote }}
{{- $telemetry := .Values.telemetry | default dict }}
{{- $collector := $telemetry.collector | default dict }}
{{- $otlp := $telemetry.otlp | default dict }}
{{- $prom := $telemetry.prometheus | default dict }}
{{- if or $collector.enabled $otlp.endpoint }}
SAP_OTEL_EXPORTER_OTLP_ENDPOINT: {{ default (printf "http://%s-otel-collector:4318" (include "sap.fullname" .)) $otlp.endpoint | quote }}
SAP_OTEL_TRACES: {{ if ne $otlp.traces false }}"true"{{ else }}"false"{{ end }}
SAP_OTEL_METRICS: {{ if ne $otlp.metrics false }}"true"{{ else }}"false"{{ end }}
{{- end }}
{{- if $prom.enabled }}
SAP_TELEMETRY_PROMETHEUS_BIND: {{ printf "0.0.0.0:%v" ($prom.port | default 9100) | quote }}
{{- if $prom.token }}
SAP_TELEMETRY_PROMETHEUS_TOKEN: {{ $prom.token | quote }}
{{- end }}
{{- end }}
SAP_DEPLOYMENT_ENVIRONMENT: {{ ($telemetry.environment | default "default") | quote }}
{{- end -}}

{{- define "sap.workerEnvDefaults" -}}
SAP_ROLES: {{ if .Values.correction.enabled }}"recordings"{{ else }}"recordings,correction"{{ end }}
SAP_HEALTH_BIND: {{ printf "0.0.0.0:%v" (.Values.worker.healthPort | default 8081) | quote }}
{{- if include "sap.configMapName" . }}
SAP_CONFIG: {{ printf "%s/sap.toml" .Values.sapConfig.mountPath | quote }}
{{- end }}
SAP_AUDIO_DIR: {{ .Values.audio.dir | quote }}
SAP_LOG_FILTER: {{ .Values.logging.filter | quote }}
SAP_LOG_FORMAT: {{ .Values.logging.format | quote }}
SAP_SHUTDOWN_TIMEOUT_SECONDS: {{ .Values.shutdown.timeoutSeconds | toString | quote }}
SAP_MIGRATE_ON_START: {{ if .Values.migrations.runOnStart }}"true"{{ else if .Values.migrations.enabled }}"false"{{ else }}"true"{{ end }}
SAP_WORKER_CONCURRENCY: {{ .Values.worker.concurrency | toString | quote }}
SAP_WORKER_QUEUES: {{ include "sap.workerQueuesCsv" . | quote }}
SAP_CORRECTION_MAX_PENDING: {{ if kindIs "invalid" .Values.correction.maxPending }}"64"{{ else }}{{ .Values.correction.maxPending | toString | quote }}{{ end }}
SAP_CORRECTION_MAX_AGE_MS: {{ if kindIs "invalid" .Values.correction.maxAgeMs }}"30000"{{ else }}{{ .Values.correction.maxAgeMs | toString | quote }}{{ end }}
SAP_ASR_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-whisper") | quote }}
SAP_ASR_TERTIARY_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-parakeet") | quote }}
SAP_DIARIZATION_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-diarization") | quote }}
SAP_EMBEDDING_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-diarization") | quote }}
SAP_TTS_PRIMARY_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "vllm-qwen3-tts") | quote }}
SAP_TTS_FALLBACK_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "torch-chatterbox") | quote }}
{{- $telemetry := .Values.telemetry | default dict }}
{{- $collector := $telemetry.collector | default dict }}
{{- $otlp := $telemetry.otlp | default dict }}
{{- $prom := $telemetry.prometheus | default dict }}
{{- if or $collector.enabled $otlp.endpoint }}
SAP_OTEL_EXPORTER_OTLP_ENDPOINT: {{ default (printf "http://%s-otel-collector:4318" (include "sap.fullname" .)) $otlp.endpoint | quote }}
SAP_OTEL_TRACES: {{ if ne $otlp.traces false }}"true"{{ else }}"false"{{ end }}
SAP_OTEL_METRICS: {{ if ne $otlp.metrics false }}"true"{{ else }}"false"{{ end }}
{{- end }}
{{- if $prom.enabled }}
SAP_TELEMETRY_PROMETHEUS_BIND: {{ printf "0.0.0.0:%v" ($prom.port | default 9100) | quote }}
{{- if $prom.token }}
SAP_TELEMETRY_PROMETHEUS_TOKEN: {{ $prom.token | quote }}
{{- end }}
{{- end }}
SAP_DEPLOYMENT_ENVIRONMENT: {{ ($telemetry.environment | default "default") | quote }}
{{- end -}}

{{- define "sap.gpuWorkerConfigMapName" -}}
{{- if .Values.gpuWorker.config.existingConfigMap -}}
{{- .Values.gpuWorker.config.existingConfigMap -}}
{{- else if and .Values.gpuWorker.config.create .Values.gpuWorker.config.toml -}}
{{- default (printf "%s-gpu-worker-config" (include "sap.fullname" .)) .Values.gpuWorker.config.name -}}
{{- end -}}
{{- end -}}

{{- define "sap.liveEnvDefaults" -}}
SAP_ROLES: "live"
SAP_BIND: {{ printf "0.0.0.0:%v" .Values.live.port | quote }}
{{- if include "sap.configMapName" . }}
SAP_CONFIG: {{ printf "%s/sap.toml" .Values.sapConfig.mountPath | quote }}
{{- end }}
SAP_AUDIO_DIR: {{ .Values.audio.dir | quote }}
SAP_AUTH_MODE: "api_key"
SAP_LIVE_MAX_SESSIONS: {{ if kindIs "invalid" .Values.live.maxSessions }}"64"{{ else }}{{ .Values.live.maxSessions | toString | quote }}{{ end }}
SAP_LOG_FILTER: {{ .Values.logging.filter | quote }}
SAP_LOG_FORMAT: {{ .Values.logging.format | quote }}
SAP_SHUTDOWN_TIMEOUT_SECONDS: {{ .Values.shutdown.timeoutSeconds | toString | quote }}
SAP_MIGRATE_ON_START: {{ if .Values.migrations.runOnStart }}"true"{{ else if .Values.migrations.enabled }}"false"{{ else }}"true"{{ end }}
SAP_ASR_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-whisper") | quote }}
SAP_ASR_TERTIARY_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-parakeet") | quote }}
SAP_DIARIZATION_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-diarization") | quote }}
SAP_EMBEDDING_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-diarization") | quote }}
SAP_TTS_PRIMARY_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "vllm-qwen3-tts") | quote }}
SAP_TTS_FALLBACK_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "torch-chatterbox") | quote }}
{{- end -}}

{{- define "sap.correctionEnvDefaults" -}}
SAP_ROLES: "correction"
SAP_HEALTH_BIND: {{ printf "0.0.0.0:%v" (.Values.correction.healthPort | default 8081) | quote }}
{{- if include "sap.configMapName" . }}
SAP_CONFIG: {{ printf "%s/sap.toml" .Values.sapConfig.mountPath | quote }}
{{- end }}
SAP_AUDIO_DIR: {{ .Values.audio.dir | quote }}
SAP_LOG_FILTER: {{ .Values.logging.filter | quote }}
SAP_LOG_FORMAT: {{ .Values.logging.format | quote }}
SAP_SHUTDOWN_TIMEOUT_SECONDS: {{ .Values.shutdown.timeoutSeconds | toString | quote }}
SAP_MIGRATE_ON_START: {{ if .Values.migrations.runOnStart }}"true"{{ else if .Values.migrations.enabled }}"false"{{ else }}"true"{{ end }}
SAP_WORKER_CONCURRENCY: {{ .Values.correction.concurrency | toString | quote }}
SAP_CORRECTION_CONCURRENCY: {{ .Values.correction.concurrency | toString | quote }}
SAP_CORRECTION_MAX_PENDING: {{ if kindIs "invalid" .Values.correction.maxPending }}"64"{{ else }}{{ .Values.correction.maxPending | toString | quote }}{{ end }}
SAP_CORRECTION_MAX_AGE_MS: {{ if kindIs "invalid" .Values.correction.maxAgeMs }}"30000"{{ else }}{{ .Values.correction.maxAgeMs | toString | quote }}{{ end }}
SAP_ASR_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-whisper") | quote }}
SAP_ASR_TERTIARY_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-parakeet") | quote }}
SAP_DIARIZATION_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-diarization") | quote }}
SAP_EMBEDDING_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "onnx-diarization") | quote }}
SAP_TTS_PRIMARY_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "vllm-qwen3-tts") | quote }}
SAP_TTS_FALLBACK_URL: {{ include "sap.modelServiceUrl" (dict "root" . "name" "torch-chatterbox") | quote }}
{{- end -}}

{{- define "sap.gpuWorkerEnvDefaults" -}}
SAP_ROLES: {{ .Values.gpuWorker.roles | default "recordings" | quote }}
SAP_BIND: {{ printf "0.0.0.0:%v" (.Values.gpuWorker.healthPort | default 8081) | quote }}
SAP_HEALTH_BIND: {{ printf "0.0.0.0:%v" (.Values.gpuWorker.healthPort | default 8081) | quote }}
{{- if include "sap.gpuWorkerConfigMapName" . }}
SAP_CONFIG: {{ printf "%s/gpu-worker.toml" (.Values.gpuWorker.config.mountPath | default "/etc/sap") | quote }}
{{- else if include "sap.configMapName" . }}
SAP_CONFIG: {{ printf "%s/sap.toml" .Values.sapConfig.mountPath | quote }}
{{- end }}
SAP_AUDIO_DIR: {{ .Values.audio.dir | quote }}
SAP_LOG_FILTER: {{ .Values.logging.filter | quote }}
SAP_LOG_FORMAT: {{ .Values.logging.format | quote }}
SAP_SHUTDOWN_TIMEOUT_SECONDS: {{ .Values.shutdown.timeoutSeconds | toString | quote }}
SAP_MIGRATE_ON_START: {{ if .Values.migrations.runOnStart }}"true"{{ else if .Values.migrations.enabled }}"false"{{ else }}"true"{{ end }}
SAP_WORKER_CONCURRENCY: {{ .Values.gpuWorker.concurrency | toString | quote }}
SAP_WORKER_QUEUES: {{ include "sap.gpuWorkerQueuesCsv" . | quote }}
SAP_ASR_BATCH_SIZE: {{ if kindIs "invalid" .Values.gpuWorker.asrBatchSize }}"4"{{ else }}{{ .Values.gpuWorker.asrBatchSize | toString | quote }}{{ end }}
SAP_ASR_BATCH_WAIT_MS: {{ if kindIs "invalid" .Values.gpuWorker.asrBatchWaitMs }}"20"{{ else }}{{ .Values.gpuWorker.asrBatchWaitMs | toString | quote }}{{ end }}
SAP_ASR_MAX_PARALLEL_SEGMENTS: {{ if kindIs "invalid" .Values.gpuWorker.asrMaxParallelSegments }}"8"{{ else }}{{ .Values.gpuWorker.asrMaxParallelSegments | toString | quote }}{{ end }}
{{- end -}}

{{- define "sap.modelEnvDefaults" -}}
SAP_LOG_FILTER: {{ .root.Values.logging.filter | quote }}
SAP_LOG_FORMAT: {{ .root.Values.logging.format | quote }}
{{- $telemetry := .root.Values.telemetry | default dict }}
{{- $collector := $telemetry.collector | default dict }}
{{- $otlp := $telemetry.otlp | default dict }}
{{- $prom := $telemetry.prometheus | default dict }}
{{- if or $collector.enabled $otlp.endpoint }}
SAP_OTEL_EXPORTER_OTLP_ENDPOINT: {{ default (printf "http://%s-otel-collector:4318" (include "sap.fullname" .root)) $otlp.endpoint | quote }}
SAP_OTEL_TRACES: {{ if ne $otlp.traces false }}"true"{{ else }}"false"{{ end }}
SAP_OTEL_METRICS: {{ if ne $otlp.metrics false }}"true"{{ else }}"false"{{ end }}
{{- end }}
{{- if $prom.enabled }}
SAP_TELEMETRY_PROMETHEUS_BIND: {{ printf "0.0.0.0:%v" ($prom.port | default 9100) | quote }}
{{- if $prom.token }}
SAP_TELEMETRY_PROMETHEUS_TOKEN: {{ $prom.token | quote }}
{{- end }}
{{- end }}
SAP_DEPLOYMENT_ENVIRONMENT: {{ ($telemetry.environment | default "default") | quote }}
{{- end -}}

{{- define "sap.workerQueuesCsv" -}}
{{- $queues := list "default" -}}
{{- with .Values.worker.queues -}}
{{- $queues = . -}}
{{- end -}}
{{- range $standard := list "recordings" "live-final" -}}
{{- if not (has $standard $queues) -}}
{{- $queues = append $queues $standard -}}
{{- end -}}
{{- end -}}
{{- join "," $queues -}}
{{- end -}}

{{- define "sap.gpuWorkerQueuesCsv" -}}
{{- $queues := list "gpu" -}}
{{- with .Values.gpuWorker.queues -}}
{{- $queues = . -}}
{{- end -}}
{{- range $standard := list "recordings" "live-final" -}}
{{- if not (has $standard $queues) -}}
{{- $queues = append $queues $standard -}}
{{- end -}}
{{- end -}}
{{- join "," $queues -}}
{{- end -}}

{{- define "sap.gpuWorkerRoles" -}}
{{- .Values.gpuWorker.roles | default "recordings" -}}
{{- end -}}

{{- define "sap.gpuWorkerHasCorrection" -}}
{{- $roles := include "sap.gpuWorkerRoles" . | lower -}}
{{- if or (contains "correction" $roles) (eq $roles "worker") -}}true{{- end -}}
{{- end -}}
