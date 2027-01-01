"""Always-on metrics, W3C trace propagation and optional OTLP/Prometheus export.

The metric names, units, labels and resource attributes match
docs/observability.json and the Rust sap-telemetry crate. Exporters are off
unless configured and never block or fail requests.
"""
from __future__ import annotations

import base64
import contextlib
import contextvars
import json
import os
import secrets
import socket
import subprocess
import threading
import time
import urllib.request
from collections import deque
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Iterator, Optional

METRICS: dict[str, dict[str, Any]] = {
    "http.server.request.duration": {"unit": "s", "kind": "histogram", "labels": ["http.request.method", "http.route", "http.response.status_code"]},
    "http.server.active_requests": {"unit": "1", "kind": "updown_counter", "labels": ["http.request.method", "http.route"]},
    "sap.api.requests": {"unit": "1", "kind": "counter", "labels": ["http.request.method", "http.route", "http.response.status_code"]},
    "sap.api.errors": {"unit": "1", "kind": "counter", "labels": ["http.request.method", "http.route", "http.response.status_code"]},
    "sap.api.websockets.open": {"unit": "1", "kind": "updown_counter", "labels": ["sap.websocket.operation"]},
    "sap.live.time_to_first_words": {"unit": "s", "kind": "histogram", "labels": ["sap.live.mode"]},
    "sap.live.audio_lag": {"unit": "s", "kind": "histogram", "labels": ["sap.live.mode"]},
    "sap.live.reconnects": {"unit": "1", "kind": "counter", "labels": ["sap.websocket.operation"]},
    "sap.jobs.queue.depth": {"unit": "1", "kind": "gauge", "labels": ["queue", "work_kind", "state"]},
    "sap.jobs.queue.oldest_age": {"unit": "s", "kind": "gauge", "labels": ["queue", "work_kind"]},
    "sap.jobs.queue.age": {"unit": "s", "kind": "histogram", "labels": ["queue", "work_kind"]},
    "sap.jobs.completed": {"unit": "1", "kind": "counter", "labels": ["queue", "work_kind"]},
    "sap.jobs.failures": {"unit": "1", "kind": "counter", "labels": ["queue", "work_kind", "error.type"]},
    "sap.jobs.retries": {"unit": "1", "kind": "counter", "labels": ["queue", "work_kind"]},
    "sap.worker.stage.duration": {"unit": "s", "kind": "histogram", "labels": ["stage", "status"]},
    "gen_ai.client.operation.duration": {"unit": "s", "kind": "histogram", "labels": ["gen_ai.operation.name", "gen_ai.request.model", "status", "error.type"]},
    "gen_ai.server.request.duration": {"unit": "s", "kind": "histogram", "labels": ["gen_ai.operation.name", "gen_ai.request.model", "status", "error.type"]},
    "sap.model.audio.seconds": {"unit": "s", "kind": "counter", "labels": ["gen_ai.operation.name", "gen_ai.request.model"]},
    "sap.model.audio.throughput": {"unit": "s/s", "kind": "histogram", "labels": ["gen_ai.operation.name", "gen_ai.request.model"]},
    "sap.model.batch.size": {"unit": "1", "kind": "histogram", "labels": ["gen_ai.operation.name", "gen_ai.request.model"]},
    "sap.model.load.duration": {"unit": "s", "kind": "histogram", "labels": ["gen_ai.request.model", "status"]},
    "sap.model.errors": {"unit": "1", "kind": "counter", "labels": ["gen_ai.operation.name", "gen_ai.request.model", "error.type"]},
    "sap.model.gpu.seconds": {"unit": "s", "kind": "counter", "labels": ["gen_ai.operation.name", "gen_ai.request.model"]},
    "sap.model.cpu.seconds": {"unit": "s", "kind": "counter", "labels": ["gen_ai.operation.name", "gen_ai.request.model"]},
    "sap.model.gpu_memory.gb_seconds": {"unit": "GB.s", "kind": "counter", "labels": ["gen_ai.operation.name", "gen_ai.request.model"]},
    "sap.model.ram.gb_seconds": {"unit": "GB.s", "kind": "counter", "labels": ["gen_ai.operation.name", "gen_ai.request.model"]},
    "sap.model.queue.duration": {"unit": "s", "kind": "histogram", "labels": ["gen_ai.operation.name", "gen_ai.request.model"]},
    "sap.machine.gpu.utilization": {"unit": "1", "kind": "gauge", "labels": ["gpu"]},
    "sap.machine.gpu.memory.used": {"unit": "By", "kind": "gauge", "labels": ["gpu"]},
    "sap.machine.gpu.memory.total": {"unit": "By", "kind": "gauge", "labels": ["gpu"]},
    "sap.machine.cpu.utilization": {"unit": "1", "kind": "gauge", "labels": []},
    "sap.machine.memory.used": {"unit": "By", "kind": "gauge", "labels": []},
    "sap.machine.disk.used": {"unit": "By", "kind": "gauge", "labels": ["mount"]},
    "sap.machine.disk.total": {"unit": "By", "kind": "gauge", "labels": ["mount"]},
    "sap.machine.network.received": {"unit": "By", "kind": "counter", "labels": ["interface"]},
    "sap.machine.network.transmitted": {"unit": "By", "kind": "counter", "labels": ["interface"]},
    "db.client.operation.duration": {"unit": "s", "kind": "histogram", "labels": ["db.system", "db.operation.name", "status"]},
}

LATENCY_BUCKETS = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0]
RATIO_BUCKETS = [0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 25.0, 50.0, 100.0]
DISALLOWED_LABEL_TOKENS = {
    "tenant", "app", "user", "recording", "session", "transcript", "prompt",
    "speaker", "email", "cookie", "credential", "secret", "authorization", "password",
}
SENSITIVE_ATTRIBUTES = {
    "transcript", "prompt", "speaker_name", "speaker_names", "user_ref",
    "user_reference", "content", "text", "authorization", "cookie",
    "audio_base64", "email", "secret", "password",
}
RESOURCE_ATTRIBUTE_KEYS = [
    "service.name", "service.version", "service.instance.id", "service.namespace",
    "deployment.environment.name", "telemetry.sdk.name", "telemetry.sdk.language",
]

_CURRENT_TRACE: contextvars.ContextVar[Optional["TraceContext"]] = contextvars.ContextVar("sap_trace", default=None)


def _bool_env(name: str, default: bool) -> bool:
    value = os.environ.get(name)
    if value is None:
        return default
    return value.strip().lower() in {"1", "true", "yes", "on"}


def _int_env(name: str, default: int) -> int:
    try:
        return max(1, int(os.environ.get(name, str(default))))
    except ValueError:
        return default


def _metrics_for(name: str) -> Optional[dict[str, Any]]:
    return METRICS.get(name)


def _bounds_for(name: str) -> list[float]:
    return RATIO_BUCKETS if name in {"sap.model.audio.throughput", "sap.model.batch.size"} else LATENCY_BUCKETS


def disallowed_label_key(key: str) -> bool:
    lower = key.lower()
    if lower in SENSITIVE_ATTRIBUTES:
        return True
    tokens = "".join(ch if ch.isalnum() else " " for ch in lower).split()
    return any(token in DISALLOWED_LABEL_TOKENS for token in tokens)


def sensitive_attribute_key(key: str) -> bool:
    lower = key.lower()
    if lower in SENSITIVE_ATTRIBUTES:
        return True
    tokens = "".join(ch if ch.isalnum() else " " for ch in lower).split()
    return any(token in {
        "transcript", "transcripts", "prompt", "prompts", "speaker_name",
        "speaker_names", "user_ref", "user_reference", "content", "text",
        "authorization", "cookie", "password", "secret",
    } for token in tokens)


def validate_metric_labels(metric: str, labels: dict[str, str]) -> bool:
    spec = _metrics_for(metric)
    if spec is None:
        return False
    for key in labels:
        if disallowed_label_key(key) or key not in spec["labels"]:
            return False
    return True


class TraceContext:
    def __init__(self, trace_id: str, span_id: str, trace_flags: int = 1, trace_state: Optional[str] = None):
        self.trace_id = trace_id
        self.span_id = span_id
        self.trace_flags = trace_flags
        self.trace_state = trace_state

    @classmethod
    def new_root(cls) -> "TraceContext":
        return cls(secrets.token_hex(16), secrets.token_hex(8), 1)

    @classmethod
    def parse(cls, traceparent: Optional[str], tracestate: Optional[str] = None) -> Optional["TraceContext"]:
        if not traceparent:
            return None
        parts = traceparent.strip().split("-")
        if len(parts) != 4 or parts[0] != "00":
            return None
        trace_id, span_id, flags = parts[1], parts[2], parts[3]
        if len(trace_id) != 32 or len(span_id) != 16 or len(flags) != 2:
            return None
        try:
            int(trace_id, 16)
            int(span_id, 16)
            parsed_flags = int(flags, 16)
        except ValueError:
            return None
        if trace_id == "0" * 32 or span_id == "0" * 16:
            return None
        return cls(trace_id.lower(), span_id.lower(), parsed_flags, (tracestate or "").strip() or None)

    def child(self) -> "TraceContext":
        return TraceContext(self.trace_id, secrets.token_hex(8), self.trace_flags, self.trace_state)

    def traceparent(self) -> str:
        return f"00-{self.trace_id}-{self.span_id}-{self.trace_flags:02x}"


def current_trace_context() -> Optional[TraceContext]:
    return _CURRENT_TRACE.get()


class Span:
    def __init__(self, telemetry: "TelemetryService", context: TraceContext, parent_span_id: Optional[str], name: str, kind: int = 1):
        self.telemetry = telemetry
        self.ctx = context
        self.parent_span_id = parent_span_id
        self.name = name
        self.kind = kind
        self.start_ns = time.time_ns()
        self.end_ns = self.start_ns
        self.attributes: dict[str, Any] = {}
        self.status = 0
        self._ended = False

    def context(self) -> TraceContext:
        return self.ctx

    def set_attribute(self, key: str, value: Any) -> None:
        if sensitive_attribute_key(key):
            return
        self.attributes[key] = value

    def end(self, status: str = "unset") -> None:
        if self._ended:
            return
        self._ended = True
        self.end_ns = time.time_ns()
        self.status = {"unset": 0, "ok": 1, "error": 2}.get(status, 0)
        self.telemetry._push_span(self)

    def __enter__(self) -> "Span":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.end("error" if exc_type else "ok")


class TelemetryService:
    def __init__(self, config: Optional[dict[str, Any]] = None):
        self.config = config or {}
        self.service_name = self.config.get("service_name", "sap-python")
        self.service_role = self.config.get("service_role", "model")
        self.service_version = self.config.get("service_version", "0.1.0")
        self.instance_id = self.config.get("instance_id", f"{socket.gethostname()}-{os.getpid()}")
        self.environment = self.config.get("environment", "default")
        self.otlp_endpoint = self.config.get("otlp_endpoint")
        self.otlp_traces = bool(self.config.get("otlp_traces", bool(self.otlp_endpoint)))
        self.otlp_metrics = bool(self.config.get("otlp_metrics", bool(self.otlp_endpoint)))
        self.otlp_timeout = float(self.config.get("otlp_timeout", 3.0))
        self.export_interval = float(self.config.get("export_interval", 15.0))
        self.prometheus_bind = self.config.get("prometheus_bind")
        self.prometheus_token = self.config.get("prometheus_token")
        self._lock = threading.Lock()
        self._series: dict[tuple[str, str], dict[str, Any]] = {}
        self._spans: deque[Span] = deque(maxlen=2048)
        self._start_ns = time.time_ns()
        self._started = False

    @classmethod
    def from_env(cls, service_name: str, service_role: str) -> "TelemetryService":
        endpoint = (os.environ.get("SAP_OTEL_EXPORTER_OTLP_ENDPOINT") or os.environ.get("OTEL_EXPORTER_OTLP_ENDPOINT") or "").strip() or None
        prometheus_bind = (os.environ.get("SAP_TELEMETRY_PROMETHEUS_BIND") or "").strip() or None
        return cls({
            "service_name": service_name,
            "service_role": service_role,
            "service_version": os.environ.get("SAP_SERVICE_VERSION") or "0.1.0",
            "instance_id": os.environ.get("SAP_SERVICE_INSTANCE_ID") or f"{socket.gethostname()}-{os.getpid()}",
            "environment": os.environ.get("SAP_DEPLOYMENT_ENVIRONMENT") or "default",
            "otlp_endpoint": endpoint,
            "otlp_traces": _bool_env("SAP_OTEL_TRACES", True) if endpoint else False,
            "otlp_metrics": _bool_env("SAP_OTEL_METRICS", True) if endpoint else False,
            "otlp_timeout": _int_env("SAP_OTEL_EXPORT_TIMEOUT_MS", 3000) / 1000.0,
            "export_interval": _int_env("SAP_OTEL_EXPORT_INTERVAL_MS", 15000) / 1000.0,
            "prometheus_bind": prometheus_bind,
            "prometheus_token": os.environ.get("SAP_TELEMETRY_PROMETHEUS_TOKEN") or None,
        })

    def start_exporters(self) -> bool:
        if self._started:
            return True
        if not self.otlp_endpoint and not self.prometheus_bind:
            return False
        self._started = True
        if self.otlp_endpoint:
            threading.Thread(target=self._otlp_loop, daemon=True, name=f"{self.service_name}-otlp").start()
        if self.prometheus_bind:
            threading.Thread(target=self._prometheus_loop, daemon=True, name=f"{self.service_name}-prometheus").start()
        return True

    def _new_aggregate(self, metric: str) -> dict[str, Any]:
        spec = METRICS[metric]
        return {
            "count": 0, "sum": 0.0, "min": None, "max": None, "last": None,
            "buckets": [0] * (len(_bounds_for(metric)) + 1) if spec["kind"] == "histogram" else None,
        }

    def _observe_agg(self, agg: dict[str, Any], metric: str, value: float) -> None:
        agg["count"] += 1
        agg["sum"] += value
        agg["min"] = value if agg["min"] is None else min(agg["min"], value)
        agg["max"] = value if agg["max"] is None else max(agg["max"], value)
        agg["last"] = value
        if _metrics_for(metric)["kind"] == "histogram":
            bounds = _bounds_for(metric)
            index = len(bounds)
            for i, bound in enumerate(bounds):
                if value <= bound:
                    index = i
                    break
            buckets = agg["buckets"]
            if len(buckets) != len(bounds) + 1:
                buckets = [0] * (len(bounds) + 1)
                agg["buckets"] = buckets
            buckets[index] += 1

    def _record(self, metric: str, labels: dict[str, str], value: float) -> None:
        if metric not in METRICS:
            return
        try:
            value = float(value)
        except (TypeError, ValueError):
            return
        if value != value or value in (float("inf"), float("-inf")):
            return
        clean = {str(k): str(v) for k, v in labels.items()}
        if not validate_metric_labels(metric, clean):
            return
        label_key = json.dumps(clean, sort_keys=True, separators=(",", ":"))
        minute = int(time.time() // 60)
        with self._lock:
            entry = self._series.get((metric, label_key))
            if entry is None:
                entry = {
                    "metric": metric, "labels": clean,
                    "current": self._new_aggregate(metric),
                    "minute": minute,
                    "minute_agg": self._new_aggregate(metric),
                    "completed": [],
                }
                self._series[(metric, label_key)] = entry
            if entry["minute"] != minute:
                if entry["minute_agg"]["count"] > 0:
                    entry["completed"].append((entry["minute"], entry["minute_agg"]))
                    entry["completed"] = entry["completed"][-180:]
                entry["minute"] = minute
                entry["minute_agg"] = self._new_aggregate(metric)
            self._observe_agg(entry["current"], metric, value)
            self._observe_agg(entry["minute_agg"], metric, value)

    def record_counter(self, metric: str, labels: Optional[dict[str, str]] = None, value: float = 1.0) -> None:
        self._record(metric, labels or {}, value)

    def record_updown(self, metric: str, labels: Optional[dict[str, str]] = None, delta: float = 1.0) -> None:
        self._record(metric, labels or {}, delta)

    def record_gauge(self, metric: str, labels: Optional[dict[str, str]] = None, value: float = 0.0) -> None:
        self._record(metric, labels or {}, value)

    def record_histogram(self, metric: str, labels: Optional[dict[str, str]] = None, value: float = 0.0) -> None:
        self._record(metric, labels or {}, value)

    def record_duration(self, metric: str, labels: Optional[dict[str, str]] = None, duration: float = 0.0) -> None:
        self._record(metric, labels or {}, duration)

    def start_span(self, parent: Optional[TraceContext], name: str, kind: int = 1) -> Span:
        parent = parent or current_trace_context()
        if parent is None:
            context = TraceContext.new_root()
            parent_span_id = None
        else:
            context = parent.child()
            parent_span_id = parent.span_id
        return Span(self, context, parent_span_id, name, kind)

    def _push_span(self, span: Span) -> None:
        with self._lock:
            self._spans.append(span)

    def take_spans(self) -> list[Span]:
        with self._lock:
            spans = list(self._spans)
            self._spans.clear()
            return spans

    def snapshot(self) -> list[dict[str, Any]]:
        with self._lock:
            points = []
            for entry in self._series.values():
                metric = entry["metric"]
                kind = METRICS[metric]["kind"]
                current = entry["current"]
                points.append({
                    "metric": metric, "unit": METRICS[metric]["unit"], "kind": kind,
                    "labels": dict(entry["labels"]), "current": dict(current),
                })
            return points

    def take_minute_summaries(self, now_minute: Optional[int] = None) -> list[dict[str, Any]]:
        now_minute = int(time.time() // 60) if now_minute is None else now_minute
        rows: list[dict[str, Any]] = []
        with self._lock:
            for entry in self._series.values():
                metric = entry["metric"]
                if entry["minute"] < now_minute and entry["minute_agg"]["count"] > 0:
                    entry["completed"].append((entry["minute"], entry["minute_agg"]))
                    entry["minute"] = now_minute
                    entry["minute_agg"] = self._new_aggregate(metric)
                labels = entry["labels"]
                labels_key = json.dumps(labels, sort_keys=True, separators=(",", ":"))
                for minute, agg in list(entry["completed"]):
                    rows.append(self._summary_row(entry, minute, agg, labels, labels_key))
                entry["completed"] = []
                if entry["minute"] == now_minute and entry["minute_agg"]["count"] > 0:
                    rows.append(self._summary_row(entry, now_minute, entry["minute_agg"], labels, labels_key))
        return rows

    def _summary_row(self, entry, minute, agg, labels, labels_key):
        metric = entry["metric"]
        spec = METRICS[metric]
        bounds = _bounds_for(metric) if spec["kind"] == "histogram" else []
        counts = agg["buckets"] if spec["kind"] == "histogram" else []
        return {
            "minute": minute, "replica_id": self.instance_id,
            "service_name": self.service_name, "service_role": self.service_role,
            "metric": metric, "unit": spec["unit"], "kind": spec["kind"],
            "labels": dict(labels), "labels_key": labels_key,
            "count": agg["count"], "sum": agg["sum"], "min": agg["min"], "max": agg["max"],
            "bucket_bounds": list(bounds), "bucket_counts": list(counts),
        }

    def record_model_operation(self, operation: str, model: str, started: float,
                               audio_seconds: Optional[float] = None,
                               error_type: Optional[str] = None) -> None:
        report = estimate_usage_report(
            operation, model, started, audio_seconds, error_type
        )
        self.record_reported_usage(report, started, error_type)

    def record_reported_usage(
        self,
        report: dict[str, Any],
        started: float,
        error_type: Optional[str] = None,
    ) -> None:
        operation = report.get("operation", "")
        model = report.get("model", "")
        duration = max(0.0, time.perf_counter() - started)
        status = "error" if error_type or report.get("outcome") == "failed" else "ok"
        base = {"gen_ai.operation.name": operation, "gen_ai.request.model": model}
        labels = dict(base, status=status)
        if error_type:
            labels["error.type"] = error_type
            self.record_counter("sap.model.errors", dict(base, **{"error.type": error_type}))
        self.record_histogram("gen_ai.server.request.duration", labels, duration)
        audio_seconds = report.get("audio_seconds")
        if audio_seconds is not None and audio_seconds >= 0:
            self.record_counter("sap.model.audio.seconds", base, audio_seconds)
            throughput = audio_seconds / duration if duration > 0 else 0.0
            self.record_histogram("sap.model.audio.throughput", base, throughput)
        self.record_histogram(
            "sap.model.batch.size", base, float(max(1, int(report.get("batch_size", 1))))
        )
        for metric, field in (
            ("sap.model.gpu.seconds", "gpu_seconds"),
            ("sap.model.gpu_memory.gb_seconds", "gpu_memory_gb_seconds"),
            ("sap.model.cpu.seconds", "cpu_seconds"),
            ("sap.model.ram.gb_seconds", "ram_gb_seconds"),
        ):
            value = report.get(field, 0.0)
            if isinstance(value, (int, float)) and value >= 0:
                self.record_counter(metric, base, float(value))
        queue = report.get("queue_seconds", 0.0)
        if isinstance(queue, (int, float)) and queue >= 0:
            self.record_histogram("sap.model.queue.duration", base, float(queue))

    def model_operation(self, operation: str, model: str, **kwargs) -> "ModelOperation":
        return ModelOperation(self, operation, model, **kwargs)

    def record_load(self, model: str, started: float, error_type: Optional[str] = None) -> None:
        self.record_histogram(
            "sap.model.load.duration",
            {"gen_ai.request.model": model, "status": "error" if error_type else "ok"},
            max(0.0, time.perf_counter() - started),
        )
        if error_type:
            self.record_counter(
                "sap.model.errors",
                {"gen_ai.operation.name": "load", "gen_ai.request.model": model, "error.type": error_type},
            )

    def wrap_audio_stream(self, generator: Iterator[bytes], operation: str, model: str,
                          sample_rate: int) -> Iterator[bytes]:
        started = time.perf_counter()
        span = self.start_span(None, f"{operation} {model}")
        span.set_attribute("gen_ai.operation.name", operation)
        span.set_attribute("gen_ai.request.model", model)
        total_bytes = 0
        error_type: Optional[str] = None
        try:
            for chunk in generator:
                total_bytes += len(chunk)
                yield chunk
        except BaseException:
            error_type = "model_error"
            raise
        finally:
            audio_seconds = max(0, total_bytes - 44) / 2.0 / float(sample_rate) if total_bytes > 44 else 0.0
            self.record_model_operation(operation, model, started, audio_seconds, error_type)
            span.end("error" if error_type else "ok")

    def wrap_usage_audio_stream(
        self,
        generator: Iterator[bytes],
        operation: str,
        model: str,
        sample_rate: int,
        tracker: UsageTracker,
        weight: float = 1.0,
        interval_seconds: Optional[float] = None,
    ) -> Iterator[bytes]:
        """Yields NDJSON events containing base64 audio and incremental usage reports."""
        interval = USAGE_INTERVAL_SECONDS if interval_seconds is None else interval_seconds
        span = self.start_span(None, f"{operation} {model}")
        span.set_attribute("gen_ai.operation.name", operation)
        span.set_attribute("gen_ai.request.model", model)
        iterator = iter(generator)
        total_bytes = 0
        first = True
        sequence = 0
        last_flush = time.monotonic()
        interval_start = last_flush
        started = time.perf_counter()
        number_of_audio_chunks = 0
        pending: Optional[dict[str, Any]] = None
        error_type: Optional[str] = None

        def add_report(report: dict[str, Any]) -> None:
            nonlocal pending
            if pending is None:
                pending = report
                return
            for field in (
                "queue_seconds", "gpu_seconds", "gpu_memory_gb_seconds",
                "cpu_seconds", "ram_gb_seconds", "machine_seconds",
                "model_ram_gb", "model_gpu_memory_gb", "ram_gb", "gpu_memory_gb",
            ):
                pending[field] = max(0.0, pending[field] + float(report.get(field, 0.0)))
            pending["batch_size"] = max(pending["batch_size"], report["batch_size"])
            pending["batch_share"] = min(pending["batch_share"], report["batch_share"])
            pending["gpu_device_count"] = max(
                pending["gpu_device_count"], report["gpu_device_count"]
            )
            pending["gpu_device_share"] = report["gpu_device_share"]
            pending["audio_seconds"] = (
                report.get("audio_seconds")
                if report.get("audio_seconds") is not None
                else pending.get("audio_seconds")
            )
            for key, value in (report.get("qualities") or {}).items():
                if value == "estimated":
                    pending["qualities"][key] = "estimated"

        def flush(final: bool) -> dict[str, Any]:
            nonlocal sequence, last_flush, interval_start, pending
            now = time.monotonic()
            since = max(0.0, now - interval_start)
            if pending is None:
                pending = _make_usage_report(
                    operation,
                    model,
                    gpu_device_count=tracker.gpu_device_count,
                    gpu_device_share=tracker.gpu_device_share,
                )
            report = pending
            report["audio_seconds"] = (
                max(0, total_bytes - 44) / 2.0 / float(sample_rate)
                if total_bytes > 44
                else 0.0
            )
            report["streaming"] = {
                "sequence": sequence,
                "since_seconds": since,
                "final_report": final,
            }
            report["outcome"] = "failed" if error_type else "succeeded"
            report["error_type"] = error_type
            sequence += 1
            last_flush = now
            interval_start = now
            pending = None
            return report

        try:
            while True:
                ticket = tracker.begin(weight if first else 1.0, 0.0)
                first = False
                try:
                    chunk = next(iterator)
                except StopIteration:
                    report = tracker.finish(ticket, operation, model, outcome="succeeded")
                    add_report(report)
                    break
                except BaseException:
                    error_type = "model_error"
                    report = tracker.finish(
                        ticket, operation, model, outcome="failed", error_type=error_type
                    )
                    add_report(report)
                    yield (json.dumps({"type": "usage", "usage": flush(True)}) + "\n").encode()
                    raise
                report = tracker.finish(ticket, operation, model, outcome="succeeded")
                add_report(report)
                if not isinstance(chunk, (bytes, bytearray)):
                    chunk = bytes(chunk)
                total_bytes += len(chunk)
                number_of_audio_chunks += 1
                yield (json.dumps({
                    "type": "audio",
                    "data": base64.b64encode(chunk).decode("ascii"),
                }) + "\n").encode()
                if interval > 0 and time.monotonic() - last_flush >= interval:
                    yield (json.dumps({"type": "usage", "usage": flush(False)}) + "\n").encode()
            final_report = flush(True)
            yield (json.dumps({"type": "usage", "usage": final_report}) + "\n").encode()
            self.record_reported_usage(final_report, started)
        finally:
            span.end("error" if error_type else "ok")

    def _resource_attributes(self) -> list[dict[str, Any]]:
        values = {
            "service.name": self.service_name,
            "service.version": self.service_version,
            "service.instance.id": self.instance_id,
            "service.namespace": "sap",
            "deployment.environment.name": self.environment,
            "telemetry.sdk.name": "sap-telemetry",
            "telemetry.sdk.language": "python",
        }
        return [{"key": key, "value": {"stringValue": values[key]}} for key in RESOURCE_ATTRIBUTE_KEYS]

    def _traces_payload(self, spans: list[Span]) -> dict[str, Any]:
        return {
            "resourceSpans": [{
                "resource": {"attributes": self._resource_attributes()},
                "scopeSpans": [{
                    "scope": {"name": "sap-telemetry", "version": self.service_version},
                    "spans": [self._span_json(span) for span in spans],
                }],
            }],
        }

    def _span_json(self, span: Span) -> dict[str, Any]:
        def attr_value(value: Any) -> dict[str, Any]:
            if isinstance(value, bool):
                return {"boolValue": value}
            if isinstance(value, int):
                return {"intValue": str(value)}
            if isinstance(value, float):
                return {"doubleValue": value}
            return {"stringValue": str(value)}
        result: dict[str, Any] = {
            "traceId": span.ctx.trace_id,
            "spanId": span.ctx.span_id,
            "name": span.name,
            "kind": span.kind,
            "startTimeUnixNano": str(span.start_ns),
            "endTimeUnixNano": str(span.end_ns),
            "attributes": [{"key": k, "value": attr_value(v)} for k, v in span.attributes.items()],
            "status": {"code": span.status},
        }
        if span.parent_span_id:
            result["parentSpanId"] = span.parent_span_id
        if span.ctx.trace_state:
            result["traceState"] = span.ctx.trace_state
        return result

    def _metrics_payload(self) -> dict[str, Any]:
        now_ns = str(time.time_ns())
        start_ns = str(getattr(self, "_start_ns", time.time_ns()))
        metrics = []
        for point in self.snapshot():
            metric = point["metric"]
            spec = METRICS[metric]
            attrs = [{"key": k, "value": {"stringValue": str(v)}} for k, v in sorted(point["labels"].items())]
            current = point["current"]
            entry: dict[str, Any] = {"name": metric, "unit": spec["unit"], "description": metric}
            if spec["kind"] == "histogram":
                bounds = _bounds_for(metric)
                entry["histogram"] = {
                    "dataPoints": [{
                        "attributes": attrs,
                        "startTimeUnixNano": start_ns,
                        "timeUnixNano": now_ns,
                        "count": str(current["count"]),
                        "sum": current["sum"],
                        "bucketCounts": [str(v) for v in current["buckets"]],
                        "explicitBounds": bounds,
                        **({"min": current["min"]} if current["min"] is not None else {}),
                        **({"max": current["max"]} if current["max"] is not None else {}),
                    }],
                    "aggregationTemporality": 2,
                }
            elif spec["kind"] == "gauge":
                entry["gauge"] = {"dataPoints": [{
                    "attributes": attrs,
                    "startTimeUnixNano": start_ns,
                    "timeUnixNano": now_ns,
                    "asDouble": current["last"] if current["last"] is not None else 0.0,
                }]}
            else:
                entry["sum"] = {
                    "dataPoints": [{
                        "attributes": attrs,
                        "startTimeUnixNano": start_ns,
                        "timeUnixNano": now_ns,
                        "asDouble": current["sum"],
                    }],
                    "aggregationTemporality": 2,
                    "isMonotonic": spec["kind"] == "counter",
                }
            metrics.append(entry)
        return {
            "resourceMetrics": [{
                "resource": {"attributes": self._resource_attributes()},
                "scopeMetrics": [{
                    "scope": {"name": "sap-telemetry", "version": self.service_version},
                    "metrics": metrics,
                }],
            }],
        }

    def render_prometheus(self) -> str:
        lines = [
            "# HELP sap_build_info Service and version information.",
            "# TYPE sap_build_info gauge",
            f'sap_build_info{{service="{self.service_name}",version="{self.service_version}",instance="{self.instance_id}"}} 1',
        ]

        def name(metric: str) -> str:
            return "".join(ch if ch.isalnum() or ch in "_:" else "_" for ch in metric)

        def label_value(value: str) -> str:
            return str(value).replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")

        def labels_text(labels: dict[str, str]) -> str:
            if not labels:
                return ""
            return "{" + ",".join(f'{name(k)}="{label_value(v)}"' for k, v in sorted(labels.items())) + "}"

        seen = None
        for point in sorted(self.snapshot(), key=lambda p: (p["metric"], sorted(p["labels"].items()))):
            metric = point["metric"]
            if metric != seen:
                kind = METRICS[metric]["kind"]
                prom_type = "histogram" if kind == "histogram" else ("counter" if kind == "counter" else "gauge")
                lines.append(f"# HELP {name(metric)} {metric}")
                lines.append(f"# TYPE {name(metric)} {prom_type}")
                seen = metric
            labels = point["labels"]
            current = point["current"]
            if METRICS[metric]["kind"] == "histogram":
                cumulative = 0
                bounds = _bounds_for(metric)
                for index, bound in enumerate(bounds):
                    cumulative += current["buckets"][index]
                    extra = dict(labels, le=f"{bound:g}")
                    lines.append(f"{name(metric)}_bucket{labels_text(extra)} {cumulative}")
                cumulative += current["buckets"][-1]
                extra = dict(labels, le="+Inf")
                lines.append(f"{name(metric)}_bucket{labels_text(extra)} {cumulative}")
                lines.append(f"{name(metric)}_sum{labels_text(labels)} {current['sum']}")
                lines.append(f"{name(metric)}_count{labels_text(labels)} {current['count']}")
            else:
                value = current["sum"] if METRICS[metric]["kind"] in ("counter", "updown_counter") else (current["last"] or 0.0)
                lines.append(f"{name(metric)}{labels_text(labels)} {value}")
        return "\n".join(lines) + "\n"

    def _signal_url(self, signal: str) -> str:
        base = (self.otlp_endpoint or "").rstrip("/")
        if base.endswith("/v1/traces") or base.endswith("/v1/metrics"):
            base = base.rsplit("/v1/", 1)[0]
        return f"{base}/v1/{signal}"

    def _post(self, url: str, payload: dict[str, Any]) -> None:
        data = json.dumps(payload).encode()
        request = urllib.request.Request(url, data=data, headers={"Content-Type": "application/json"}, method="POST")
        with urllib.request.urlopen(request, timeout=self.otlp_timeout):
            pass

    def _otlp_loop(self) -> None:
        while True:
            time.sleep(self.export_interval)
            try:
                if self.otlp_traces:
                    spans = self.take_spans()
                    if spans:
                        self._post(self._signal_url("traces"), self._traces_payload(spans))
                if self.otlp_metrics:
                    self._post(self._signal_url("metrics"), self._metrics_payload())
            except Exception:
                # Exporter failures are never allowed to affect requests.
                pass

    def _prometheus_loop(self) -> None:
        try:
            host, _, port = self.prometheus_bind.rpartition(":")
            server = ThreadingHTTPServer((host or "127.0.0.1", int(port)), self._prometheus_handler())
            server.serve_forever()
        except Exception:
            pass

    def _prometheus_handler(self):
        telemetry = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path != "/metrics":
                    self.send_response(404)
                    self.end_headers()
                    return
                if telemetry.prometheus_token:
                    if self.headers.get("Authorization") != f"Bearer {telemetry.prometheus_token}":
                        self.send_response(401)
                        self.send_header("WWW-Authenticate", "Bearer")
                        self.end_headers()
                        return
                body = telemetry.render_prometheus().encode()
                self.send_response(200)
                self.send_header("Content-Type", "text/plain; version=0.0.4; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format, *args):
                return

        return Handler


RESOURCE_ATTRIBUTE_KEYS = [
    "service.name", "service.version", "service.instance.id", "service.namespace",
    "deployment.environment.name", "telemetry.sdk.name", "telemetry.sdk.language",
]

MODEL_USAGE_CONTRACT_VERSION = 1
MODEL_USAGE_CONTRACT_HEADER = "x-sap-usage-contract"
MODEL_USAGE_RESPONSE_FIELD = "usage"
USAGE_INTERVAL_SECONDS = float(os.environ.get("SAP_USAGE_INTERVAL_SECONDS", "5") or "5")
MODEL_USAGE_FIELDS = [
    "contract_version", "operation", "model", "model_version", "outcome",
    "error_type", "audio_seconds", "tokens", "batch_size", "batch_basis",
    "batch_share", "queue_seconds", "gpu_seconds", "gpu_memory_gb_seconds",
    "cpu_seconds", "ram_gb_seconds", "machine_seconds", "gpu_device_count",
    "gpu_device_share", "model_ram_gb", "model_gpu_memory_gb", "ram_gb",
    "gpu_memory_gb", "qualities", "streaming", "request_id",
]

_MACHINE_CACHE: Optional[tuple[float, dict[str, Any]]] = None
_MACHINE_LOCK = threading.Lock()
_TRACKERS: dict[str, "UsageTracker"] = {}
_TRACKERS_LOCK = threading.Lock()


def _env_f64(name: str, default: Optional[float] = None) -> Optional[float]:
    try:
        value = float(os.environ.get(name, ""))
        if value == value and value not in (float("inf"), float("-inf")):
            return value
    except ValueError:
        pass
    return default


def _read_hostname() -> str:
    try:
        with open("/proc/sys/kernel/hostname", "r", encoding="utf-8") as handle:
            value = handle.read().strip()
            if value:
                return value
    except OSError:
        pass
    return socket.gethostname() or "unknown"


def machine_id() -> str:
    configured = os.environ.get("SAP_MACHINE_ID", "").strip()
    if configured:
        return configured
    for path in ("/etc/machine-id", "/var/lib/dbus/machine-id"):
        try:
            with open(path, "r", encoding="utf-8") as handle:
                value = handle.read().strip()
                if value:
                    return value
        except OSError:
            pass
    return _read_hostname()


def uptime_seconds() -> float:
    try:
        with open("/proc/uptime", "r", encoding="utf-8") as handle:
            value = float(handle.read().split()[0])
            if value >= 0:
                return value
    except (OSError, ValueError, IndexError):
        pass
    return 0.0


def process_rss_gb() -> float:
    try:
        with open("/proc/self/statm", "r", encoding="utf-8") as handle:
            pages = int(handle.read().split()[1])
            return pages * 4096.0 / 1024.0 / 1024.0 / 1024.0
    except (OSError, ValueError, IndexError):
        return 0.0


def process_cpu_seconds() -> Optional[float]:
    try:
        with open("/proc/self/stat", "r", encoding="utf-8") as handle:
            text = handle.read()
        fields = text.rsplit(")", 1)[1].split()
        ticks = _env_f64("SAP_CLK_TCK", 100.0) or 100.0
        return (int(fields[11]) + int(fields[12])) / ticks
    except (OSError, ValueError, IndexError):
        try:
            return time.process_time()
        except Exception:
            return None


def thread_cpu_seconds() -> Optional[float]:
    try:
        return time.thread_time()
    except Exception:
        try:
            with open("/proc/thread-self/stat", "r", encoding="utf-8") as handle:
                text = handle.read()
            fields = text.rsplit(")", 1)[1].split()
            ticks = _env_f64("SAP_CLK_TCK", 100.0) or 100.0
            return (int(fields[11]) + int(fields[12])) / ticks
        except Exception:
            return None


def _nvidia_smi(args: list[str]) -> str:
    try:
        result = subprocess.run(
            ["nvidia-smi", *args],
            capture_output=True,
            text=True,
            timeout=2.0,
            check=False,
        )
        return result.stdout if result.returncode == 0 else ""
    except Exception:
        return ""


def _probe_gpu_process_counts() -> dict[str, int]:
    text = _nvidia_smi(["--query-compute-apps=gpu_uuid,pid", "--format=csv,noheader,nounits"])
    seen: set[tuple[str, str]] = set()
    for line in text.splitlines():
        if "," not in line:
            continue
        uuid, pid = (part.strip() for part in line.split(",", 1))
        if uuid and pid:
            seen.add((uuid, pid))
    counts: dict[str, int] = {}
    for uuid, _ in seen:
        counts[uuid] = counts.get(uuid, 0) + 1
    return counts


def parse_nvidia_smi_gpu_csv(csv: str) -> list[dict[str, Any]]:
    gpus = []
    for line in csv.splitlines():
        fields = [field.strip() for field in line.split(",")]
        if len(fields) < 6:
            continue
        try:
            gpu = {
                "index": int(fields[0]),
                "name": fields[1],
                "uuid": fields[2],
                "memory_total_mb": max(0.0, float(fields[3])),
                "memory_used_mb": max(0.0, float(fields[4])),
                "utilization_percent": max(0.0, float(fields[5])),
                "process_count": 1,
            }
        except ValueError:
            continue
        gpus.append(gpu)
    return gpus


def _probe_gpus() -> list[dict[str, Any]]:
    text = _nvidia_smi([
        "--query-gpu=index,name,uuid,memory.total,memory.used,utilization.gpu",
        "--format=csv,noheader,nounits",
    ])
    gpus = parse_nvidia_smi_gpu_csv(text)
    counts = _probe_gpu_process_counts()
    for gpu in gpus:
        gpu["process_count"] = counts.get(gpu["uuid"], 0) or 1
    return gpus


def device_share(gpus: list[dict[str, Any]]) -> float:
    for name in ("SAP_GPU_DEVICE_SHARE", "SAP_GPU_SHARE"):
        value = _env_f64(name)
        if value is not None and 0.0 < value <= 1.0:
            return value
    busiest = max((int(gpu.get("process_count", 0)) for gpu in gpus), default=0)
    return 1.0 / busiest if busiest > 1 else 1.0


def _cpu_model() -> str:
    try:
        with open("/proc/cpuinfo", "r", encoding="utf-8") as handle:
            for line in handle:
                if ":" in line:
                    key, value = line.split(":", 1)
                    if key.strip() in ("model name", "Hardware", "Processor") and value.strip():
                        return value.strip()
    except OSError:
        pass
    return os.uname().machine if hasattr(os, "uname") else "unknown"


def _memory_total_bytes() -> int:
    return int(_memory_used_and_total()[1])


def _memory_used_and_total() -> tuple[int, int]:
    total = 0
    available = 0
    try:
        with open("/proc/meminfo", "r", encoding="utf-8") as handle:
            for line in handle:
                parts = line.split()
                if len(parts) < 2:
                    continue
                value = int(parts[1]) * 1024
                if line.startswith("MemTotal:"):
                    total = value
                elif line.startswith("MemAvailable:"):
                    available = value
    except (OSError, ValueError):
        pass
    return max(0, total - available), total


def _disk_usage() -> tuple[int, int]:
    try:
        result = subprocess.run(
            ["df", "-B1", "--output=used,size", "/"],
            capture_output=True,
            text=True,
            timeout=2.0,
            check=False,
        )
        if result.returncode == 0:
            line = result.stdout.splitlines()[1] if len(result.stdout.splitlines()) > 1 else ""
            fields = line.split()
            if len(fields) >= 2:
                return int(fields[0]), int(fields[1])
    except Exception:
        pass
    return 0, 0


def _network_totals() -> list[tuple[str, int, int]]:
    rows = []
    try:
        with open("/proc/net/dev", "r", encoding="utf-8") as handle:
            for line in list(handle)[2:]:
                if ":" not in line:
                    continue
                name, rest = line.split(":", 1)
                name = name.strip()
                if name == "lo":
                    continue
                fields = rest.split()
                if len(fields) > 9:
                    try:
                        rows.append((name, int(fields[0]), int(fields[8])))
                    except ValueError:
                        continue
    except OSError:
        pass
    return rows


_CPU_SAMPLE: Optional[tuple[int, int]] = None
_CPU_LOCK = threading.Lock()


def cpu_utilization() -> float:
    global _CPU_SAMPLE
    try:
        with open("/proc/stat", "r", encoding="utf-8") as handle:
            line = handle.readline()
        values = [int(value) for value in line.split()[1:]]
        if len(values) < 4:
            return 0.0
        idle = values[3] + (values[4] if len(values) > 4 else 0)
        total = sum(values)
        with _CPU_LOCK:
            previous = _CPU_SAMPLE
            _CPU_SAMPLE = (total, idle)
        if previous is None:
            return 0.0
        total_delta = max(0, total - previous[0])
        idle_delta = max(0, idle - previous[1])
        if total_delta == 0:
            return 0.0
        return max(0.0, min(1.0, (total_delta - idle_delta) / total_delta))
    except (OSError, ValueError):
        return 0.0


def probe_machine(refresh: bool = False) -> dict[str, Any]:
    global _MACHINE_CACHE
    now = time.monotonic()
    with _MACHINE_LOCK:
        if not refresh and _MACHINE_CACHE is not None and now - _MACHINE_CACHE[0] < 5.0:
            return _MACHINE_CACHE[1]
    gpus = _probe_gpus()
    cpu_count = os.cpu_count() or 1
    _, memory_total = _memory_used_and_total()
    hardware = {
        "os": os.uname().sysname.lower() if hasattr(os, "uname") else "unknown",
        "arch": os.uname().machine if hasattr(os, "uname") else "unknown",
        "hostname": _read_hostname(),
        "cpu_model": _cpu_model(),
        "cpu_count": cpu_count,
        "memory_total_bytes": memory_total,
        "gpus": gpus,
    }
    summary = {
        "machine_id": machine_id(),
        "instance_type": (
            os.environ.get("SAP_INSTANCE_TYPE")
            or os.environ.get("INSTANCE_TYPE")
            or os.environ.get("AWS_INSTANCE_TYPE")
            or "unknown"
        ).strip() or "unknown",
        "uptime_seconds": uptime_seconds(),
        "hardware": hardware,
        "gpu_count": len(gpus),
        "gpu_device_share": device_share(gpus),
        "ram_total_gb": memory_total / 1024.0 / 1024.0 / 1024.0,
        "gpu_memory_total_gb": sum(gpu["memory_total_mb"] / 1024.0 for gpu in gpus),
        "gpu_memory_used_gb": sum(gpu["memory_used_mb"] / 1024.0 for gpu in gpus),
        "cpu_count": cpu_count,
    }
    with _MACHINE_LOCK:
        _MACHINE_CACHE = (now, summary)
    return summary


def reset_machine_cache() -> None:
    global _MACHINE_CACHE
    with _MACHINE_LOCK:
        _MACHINE_CACHE = None


def record_machine_metrics(telemetry: Optional["TelemetryService"] = None) -> dict[str, Any]:
    service = telemetry or get_telemetry()
    machine = probe_machine(refresh=True)
    gpus = machine["hardware"]["gpus"]
    if not gpus:
        service.record_gauge("sap.machine.gpu.utilization", {"gpu": "none"}, 0.0)
        service.record_gauge("sap.machine.gpu.memory.used", {"gpu": "none"}, 0.0)
        service.record_gauge("sap.machine.gpu.memory.total", {"gpu": "none"}, 0.0)
    else:
        for gpu in gpus:
            label = {"gpu": str(gpu["index"])}
            service.record_gauge(
                "sap.machine.gpu.utilization",
                label,
                max(0.0, min(1.0, gpu["utilization_percent"] / 100.0)),
            )
            service.record_gauge(
                "sap.machine.gpu.memory.used",
                label,
                gpu["memory_used_mb"] * 1024.0 * 1024.0,
            )
            service.record_gauge(
                "sap.machine.gpu.memory.total",
                label,
                gpu["memory_total_mb"] * 1024.0 * 1024.0,
            )
    service.record_gauge("sap.machine.cpu.utilization", {}, cpu_utilization())
    used, _total = _memory_used_and_total()
    service.record_gauge("sap.machine.memory.used", {}, float(used))
    disk_used, disk_total = _disk_usage()
    service.record_gauge("sap.machine.disk.used", {"mount": "/"}, float(disk_used))
    service.record_gauge("sap.machine.disk.total", {"mount": "/"}, float(disk_total))
    for interface, received, transmitted in _network_totals():
        service.record_counter(
            "sap.machine.network.received", {"interface": interface}, float(received)
        )
        service.record_counter(
            "sap.machine.network.transmitted", {"interface": interface}, float(transmitted)
        )
    return {
        "machine_id": machine["machine_id"],
        "service_name": service.service_name,
        "service_role": service.service_role,
        "hostname": machine["hardware"]["hostname"],
        "instance_type": machine["instance_type"],
        "hardware": machine["hardware"],
        "uptime_seconds": machine["uptime_seconds"],
        "gpu_device_share": machine["gpu_device_share"],
    }


def _make_usage_report(
    operation: str,
    model: str,
    *,
    outcome: str = "succeeded",
    error_type: Optional[str] = None,
    audio_seconds: Optional[float] = None,
    tokens: Optional[int] = None,
    batch_size: int = 1,
    batch_basis: str = "requests",
    batch_share: float = 1.0,
    queue_seconds: float = 0.0,
    gpu_seconds: float = 0.0,
    gpu_memory_gb_seconds: float = 0.0,
    cpu_seconds: float = 0.0,
    ram_gb_seconds: float = 0.0,
    machine_seconds: float = 0.0,
    gpu_device_count: int = 0,
    gpu_device_share: float = 1.0,
    model_ram_gb: float = 0.0,
    model_gpu_memory_gb: float = 0.0,
    ram_gb: float = 0.0,
    gpu_memory_gb: float = 0.0,
    qualities: Optional[dict[str, str]] = None,
    streaming: Optional[dict[str, Any]] = None,
    request_id: Optional[str] = None,
    model_version: Optional[str] = None,
) -> dict[str, Any]:
    def clean(value: float) -> float:
        try:
            value = float(value)
        except (TypeError, ValueError):
            return 0.0
        return value if value == value and value >= 0.0 and value != float("inf") else 0.0

    return {
        "contract_version": MODEL_USAGE_CONTRACT_VERSION,
        "operation": operation,
        "model": model,
        "model_version": model_version,
        "outcome": outcome,
        "error_type": error_type,
        "audio_seconds": None if audio_seconds is None else clean(audio_seconds),
        "tokens": tokens,
        "batch_size": max(1, int(batch_size)),
        "batch_basis": batch_basis,
        "batch_share": max(0.0, min(1.0, clean(batch_share))),
        "queue_seconds": clean(queue_seconds),
        "gpu_seconds": clean(gpu_seconds),
        "gpu_memory_gb_seconds": clean(gpu_memory_gb_seconds),
        "cpu_seconds": clean(cpu_seconds),
        "ram_gb_seconds": clean(ram_gb_seconds),
        "machine_seconds": clean(machine_seconds),
        "gpu_device_count": int(gpu_device_count),
        "gpu_device_share": max(0.0, min(1.0, clean(gpu_device_share))),
        "model_ram_gb": clean(model_ram_gb),
        "model_gpu_memory_gb": clean(model_gpu_memory_gb),
        "ram_gb": clean(ram_gb),
        "gpu_memory_gb": clean(gpu_memory_gb),
        "qualities": dict(qualities or {}),
        "streaming": streaming,
        "request_id": request_id,
    }


def estimate_usage_report(
    operation: str,
    model: str,
    started: float,
    audio_seconds: Optional[float] = None,
    error_type: Optional[str] = None,
    *,
    queue_seconds: float = 0.0,
) -> dict[str, Any]:
    machine = probe_machine()
    elapsed = max(0.0, time.perf_counter() - started)
    queue = max(0.0, queue_seconds)
    execution = max(0.0, elapsed - queue)
    model_ram = _env_f64("SAP_MODEL_RAM_GB")
    if model_ram is None:
        model_ram = max(0.25, min(process_rss_gb(), 8.0))
    model_gpu = _env_f64("SAP_MODEL_GPU_MEMORY_GB")
    if model_gpu is None:
        model_gpu = (
            max(0.25, min(machine["gpu_memory_used_gb"], 4.0))
            if machine["gpu_count"] > 0
            else 0.0
        )
    qualities = {
        "cpu_seconds": "estimated",
        "ram_gb_seconds": "estimated",
        "machine_seconds": "estimated",
    }
    gpu_seconds = 0.0
    gpu_mem_seconds = 0.0
    if machine["gpu_count"] > 0:
        gpu_seconds = execution * machine["gpu_device_share"]
        gpu_mem_seconds = model_gpu * execution * machine["gpu_device_share"]
        qualities["gpu_seconds"] = "estimated"
        qualities["gpu_memory_gb_seconds"] = "estimated"
    else:
        qualities["gpu_seconds"] = "measured"
        qualities["gpu_memory_gb_seconds"] = "measured"
    cpu_count = max(1, machine["cpu_count"])
    machine_seconds = (
        gpu_seconds / max(1, machine["gpu_count"])
        if machine["gpu_count"] > 0
        else execution / cpu_count
    )
    return _make_usage_report(
        operation,
        model,
        outcome="failed" if error_type else "succeeded",
        error_type=error_type,
        audio_seconds=audio_seconds,
        queue_seconds=queue,
        gpu_seconds=gpu_seconds,
        gpu_memory_gb_seconds=gpu_mem_seconds,
        cpu_seconds=execution,
        ram_gb_seconds=model_ram * execution,
        machine_seconds=machine_seconds,
        gpu_device_count=machine["gpu_count"],
        gpu_device_share=machine["gpu_device_share"],
        model_ram_gb=model_ram,
        model_gpu_memory_gb=model_gpu,
        ram_gb=max(process_rss_gb(), model_ram),
        gpu_memory_gb=model_gpu,
        qualities=qualities,
    )


def report_measurements(report: dict[str, Any]) -> list[tuple[str, float, str]]:
    qualities = report.get("qualities") or {}
    values = []
    for dimension in (
        "gpu_seconds",
        "gpu_memory_gb_seconds",
        "cpu_seconds",
        "ram_gb_seconds",
        "machine_seconds",
    ):
        values.append((
            dimension,
            max(0.0, float(report.get(dimension) or 0.0)),
            qualities.get(dimension, "measured"),
        ))
    if report.get("audio_seconds") is not None:
        values.append((
            "audio_seconds",
            max(0.0, float(report.get("audio_seconds") or 0.0)),
            qualities.get("audio_seconds", "measured"),
        ))
    return values


class UsageTracker:
    """Concurrent batch and shared-memory accounting matching the Rust tracker."""

    def __init__(
        self,
        model_ram_gb: float,
        model_gpu_memory_gb: float,
        gpu_device_count: int,
        gpu_device_share: float,
        uses_gpu: bool,
        batch_basis: str = "requests",
    ):
        self.model_ram_gb = max(0.0, float(model_ram_gb))
        self.model_gpu_memory_gb = max(0.0, float(model_gpu_memory_gb))
        self.gpu_device_count = int(gpu_device_count)
        self.gpu_device_share = max(0.0, min(1.0, float(gpu_device_share)))
        self.uses_gpu = bool(uses_gpu and self.gpu_device_count > 0)
        self.batch_basis = batch_basis
        self._lock = threading.Lock()
        self._last_tick: Optional[float] = None
        self._next_id = 0
        self._active: dict[int, float] = {}
        self._tickets: dict[int, dict[str, Any]] = {}
        self._idle_seconds = 0.0
        self._idle_model_ram_gb_seconds = 0.0
        self._idle_model_gpu_memory_gb_seconds = 0.0
        self._total_gpu_seconds = 0.0

    @classmethod
    def for_service(cls, uses_gpu: bool, batch_basis: str = "requests") -> "UsageTracker":
        machine = probe_machine()
        model_ram = _env_f64("SAP_MODEL_RAM_GB")
        if model_ram is None:
            model_ram = max(0.25, process_rss_gb())
        model_gpu = _env_f64("SAP_MODEL_GPU_MEMORY_GB")
        if model_gpu is None:
            model_gpu = (
                max(0.25, min(machine["gpu_memory_used_gb"], 4.0))
                if uses_gpu and machine["gpu_count"] > 0
                else 0.0
            )
        return cls(
            model_ram,
            model_gpu,
            machine["gpu_count"],
            machine["gpu_device_share"],
            uses_gpu,
            batch_basis,
        )

    def _advance(self, now: float) -> None:
        if self._last_tick is None:
            self._last_tick = now
            return
        if now <= self._last_tick:
            return
        elapsed = now - self._last_tick
        self._last_tick = now
        if not self._active:
            self._idle_seconds += elapsed
            self._idle_model_ram_gb_seconds += elapsed * self.model_ram_gb
            if self.uses_gpu:
                self._idle_model_gpu_memory_gb_seconds += elapsed * self.model_gpu_memory_gb
            return
        total_weight = sum(self._active.values())
        if total_weight <= 0:
            return
        gpu_share = self.gpu_device_share if self.uses_gpu else 0.0
        gpu_total = elapsed * gpu_share
        self._total_gpu_seconds += gpu_total
        active_len = len(self._active)
        model_gpu_seconds = (
            elapsed * self.model_gpu_memory_gb if self.uses_gpu else 0.0
        )
        for ticket_id, weight in list(self._active.items()):
            share = weight / total_weight
            ticket = self._tickets.get(ticket_id)
            if ticket is None:
                continue
            ticket["gpu_seconds"] += gpu_total * share
            ticket["gpu_memory_gb_seconds"] += model_gpu_seconds * share
            ticket["ram_gb_seconds"] += elapsed * self.model_ram_gb * share
            if self.uses_gpu:
                ticket["machine_seconds"] += (
                    elapsed * gpu_share / max(1, self.gpu_device_count) * share
                )
            ticket["active_seconds"] += elapsed
            ticket["own_weight_seconds"] += elapsed * weight
            ticket["share_weighted_seconds"] += elapsed * share
            ticket["max_batch_size"] = max(ticket["max_batch_size"], active_len)
            ticket["max_total_weight"] = max(ticket["max_total_weight"], total_weight)

    def begin(self, weight: float = 1.0, queue_seconds: float = 0.0, now: Optional[float] = None) -> int:
        now = time.monotonic() if now is None else now
        weight = float(weight) if isinstance(weight, (int, float)) and weight > 0 else 1.0
        with self._lock:
            self._advance(now)
            ticket_id = self._next_id
            self._next_id += 1
            self._active[ticket_id] = weight
            total_weight = sum(self._active.values())
            self._tickets[ticket_id] = {
                "id": ticket_id,
                "weight": weight,
                "queue_seconds": max(0.0, float(queue_seconds)),
                "thread_cpu_start": thread_cpu_seconds(),
                "started": now,
                "max_batch_size": len(self._active),
                "max_total_weight": total_weight,
                "own_weight_seconds": 0.0,
                "share_weighted_seconds": 0.0,
                "active_seconds": 0.0,
                "gpu_seconds": 0.0,
                "gpu_memory_gb_seconds": 0.0,
                "ram_gb_seconds": 0.0,
                "machine_seconds": 0.0,
            }
            return ticket_id

    def finish(
        self,
        ticket_id: int,
        operation: str,
        model: str,
        *,
        audio_seconds: Optional[float] = None,
        tokens: Optional[int] = None,
        outcome: str = "succeeded",
        error_type: Optional[str] = None,
        now: Optional[float] = None,
        model_version: Optional[str] = None,
    ) -> dict[str, Any]:
        now = time.monotonic() if now is None else now
        with self._lock:
            self._advance(now)
            self._active.pop(ticket_id, None)
            ticket = self._tickets.pop(ticket_id)
        elapsed = max(0.0, now - ticket["started"])
        start_cpu = ticket["thread_cpu_start"]
        end_cpu = thread_cpu_seconds()
        cpu_delta = (
            max(0.0, end_cpu - start_cpu)
            if start_cpu is not None and end_cpu is not None
            else None
        )
        cpu_seconds = cpu_delta if cpu_delta is not None else max(0.0, ticket["active_seconds"])
        if not self.uses_gpu:
            ticket["machine_seconds"] = cpu_seconds / max(1, os.cpu_count() or 1)
        rss_gb = process_rss_gb()
        extra_ram = max(0.0, rss_gb - self.model_ram_gb)
        denominator = (
            ticket["share_weighted_seconds"] / ticket["active_seconds"]
            if ticket["active_seconds"] > 0
            else 1.0
        )
        extra_share = (
            extra_ram * (ticket["active_seconds"] / max(denominator, 1e-9))
            if denominator > 0
            else extra_ram * elapsed
        )
        extra_share = min(extra_share, extra_ram * max(elapsed, ticket["active_seconds"]))
        if ticket["own_weight_seconds"] > 0:
            batch_share = max(
                0.0,
                min(1.0, ticket["share_weighted_seconds"] / ticket["own_weight_seconds"]),
            )
        elif ticket["max_total_weight"] > 0:
            batch_share = max(
                0.0, min(1.0, ticket["weight"] / ticket["max_total_weight"])
            )
        else:
            batch_share = 1.0
        qualities = {
            "gpu_seconds": "measured",
            "gpu_memory_gb_seconds": "measured",
        }
        if cpu_delta is not None:
            qualities["cpu_seconds"] = "measured"
        else:
            qualities["cpu_seconds"] = "estimated"
        qualities["ram_gb_seconds"] = "measured" if rss_gb > 0 else "estimated"
        qualities["machine_seconds"] = (
            "measured" if self.uses_gpu or cpu_delta is not None else "estimated"
        )
        return _make_usage_report(
            operation,
            model,
            outcome=outcome,
            error_type=error_type,
            audio_seconds=audio_seconds,
            tokens=tokens,
            batch_size=ticket["max_batch_size"],
            batch_basis=self.batch_basis,
            batch_share=batch_share,
            queue_seconds=ticket["queue_seconds"],
            gpu_seconds=ticket["gpu_seconds"],
            gpu_memory_gb_seconds=ticket["gpu_memory_gb_seconds"],
            cpu_seconds=cpu_seconds,
            ram_gb_seconds=ticket["ram_gb_seconds"] + extra_share,
            machine_seconds=ticket["machine_seconds"],
            gpu_device_count=self.gpu_device_count,
            gpu_device_share=self.gpu_device_share if self.uses_gpu else 1.0,
            model_ram_gb=self.model_ram_gb,
            model_gpu_memory_gb=self.model_gpu_memory_gb,
            ram_gb=rss_gb,
            gpu_memory_gb=self.model_gpu_memory_gb if self.uses_gpu else 0.0,
            qualities=qualities,
            model_version=model_version,
        )

    def idle_snapshot(self, now: Optional[float] = None) -> dict[str, float]:
        now = time.monotonic() if now is None else now
        with self._lock:
            self._advance(now)
            return {
                "idle_seconds": self._idle_seconds,
                "idle_model_ram_gb_seconds": self._idle_model_ram_gb_seconds,
                "idle_model_gpu_memory_gb_seconds": self._idle_model_gpu_memory_gb_seconds,
                "total_gpu_seconds": self._total_gpu_seconds,
            }


def service_tracker(
    key: str,
    uses_gpu: bool,
    batch_basis: str = "requests",
) -> UsageTracker:
    with _TRACKERS_LOCK:
        tracker = _TRACKERS.get(key)
        if tracker is None:
            tracker = UsageTracker.for_service(uses_gpu, batch_basis)
            _TRACKERS[key] = tracker
        return tracker


def reset_service_trackers() -> None:
    with _TRACKERS_LOCK:
        _TRACKERS.clear()


def env_uses_gpu(default: bool = False) -> bool:
    value = os.environ.get("SAP_MODEL_USES_GPU", "").strip().lower()
    if value in ("1", "true", "yes", "on", "cuda", "gpu"):
        return True
    if value in ("0", "false", "no", "off"):
        return False
    return default


class ModelOperation:
    def __init__(
        self,
        telemetry: TelemetryService,
        operation: str,
        model: str,
        *,
        tracker: Optional[UsageTracker] = None,
        weight: float = 1.0,
        queue_seconds: float = 0.0,
        uses_gpu: Optional[bool] = None,
    ):
        self.telemetry = telemetry
        self.operation = operation
        self.model = model
        self.started = time.perf_counter()
        self.audio_seconds: Optional[float] = None
        self.tokens: Optional[int] = None
        self.queue_seconds = queue_seconds
        self.tracker = tracker
        self.weight = weight
        self.uses_gpu = env_uses_gpu(False) if uses_gpu is None else uses_gpu
        self.ticket: Optional[int] = None
        self.report: Optional[dict[str, Any]] = None
        self.span = telemetry.start_span(None, f"{operation} {model}")
        self.span.set_attribute("gen_ai.operation.name", operation)
        self.span.set_attribute("gen_ai.request.model", model)
        self._token = None

    def __enter__(self) -> "ModelOperation":
        self._token = _CURRENT_TRACE.set(self.span.context())
        tracker = self.tracker or service_tracker(
            f"{self.operation}:{self.model}",
            self.uses_gpu,
            "audio_seconds" if self.audio_seconds is not None else "requests",
        )
        self.tracker = tracker
        self.ticket = tracker.begin(self.weight, self.queue_seconds)
        return self

    def set_audio_seconds(self, seconds: Optional[float]) -> None:
        self.audio_seconds = seconds

    def set_tokens(self, tokens: Optional[int]) -> None:
        self.tokens = tokens

    def __exit__(self, exc_type, exc, tb) -> None:
        if self._token is not None:
            _CURRENT_TRACE.reset(self._token)
        error_type = "model_error" if exc_type else None
        if self.tracker is not None and self.ticket is not None:
            self.report = self.tracker.finish(
                self.ticket,
                self.operation,
                self.model,
                audio_seconds=self.audio_seconds,
                tokens=self.tokens,
                outcome="failed" if exc_type else "succeeded",
                error_type=error_type,
            )
        else:
            self.report = estimate_usage_report(
                self.operation,
                self.model,
                self.started,
                self.audio_seconds,
                error_type,
                queue_seconds=self.queue_seconds,
            )
        self.telemetry.record_reported_usage(self.report, self.started, error_type)
        self.span.end("error" if exc_type else "ok")


_GLOBAL: Optional[TelemetryService] = None
_APP_MODEL: Optional[str] = None


def configure(service_name: str, service_role: str = "model") -> TelemetryService:
    global _GLOBAL
    _GLOBAL = TelemetryService.from_env(service_name, service_role)
    _GLOBAL._start_ns = time.time_ns()
    return _GLOBAL


def get_telemetry() -> TelemetryService:
    global _GLOBAL
    if _GLOBAL is None:
        _GLOBAL = TelemetryService.from_env("sap-python", "model")
        _GLOBAL._start_ns = time.time_ns()
    return _GLOBAL


def instrument_app(app, model: str) -> None:
    global _APP_MODEL
    _APP_MODEL = model
    telemetry = get_telemetry()
    telemetry.start_exporters()
    if not getattr(telemetry, "_machine_sampler_started", False):
        telemetry._machine_sampler_started = True
        start_machine_metrics_sampler()

    @app.middleware("http")
    async def telemetry_http_middleware(request, call_next):
        method = request.method
        initial_route = request.url.path
        parent = TraceContext.parse(
            request.headers.get("traceparent"),
            request.headers.get("tracestate"),
        )
        span = telemetry.start_span(parent, f"{method} {initial_route}", 2)
        span.set_attribute("http.request.method", method)
        active_labels = {"http.request.method": method, "http.route": initial_route}
        telemetry.record_updown("http.server.active_requests", active_labels, 1)
        started = time.perf_counter()
        token = _CURRENT_TRACE.set(span.context())
        status_code = 500
        try:
            response = await call_next(request)
            status_code = response.status_code
        except Exception:
            raise
        finally:
            _CURRENT_TRACE.reset(token)
            telemetry.record_updown("http.server.active_requests", active_labels, -1)
            route_obj = request.scope.get("route")
            route = getattr(route_obj, "path", "unmatched") if route_obj is not None else "unmatched"
            span.set_attribute("http.route", route)
            request_labels = {
                "http.request.method": method,
                "http.route": route,
                "http.response.status_code": str(status_code),
            }
            telemetry.record_duration(
                "http.server.request.duration",
                request_labels,
                time.perf_counter() - started,
            )
            telemetry.record_counter("sap.api.requests", request_labels, 1)
            if status_code >= 400:
                telemetry.record_counter("sap.api.errors", request_labels, 1)
            span.set_attribute("http.response.status_code", status_code)
            span.end("error" if status_code >= 500 else "ok")
        response.headers.setdefault(MODEL_USAGE_CONTRACT_HEADER, str(MODEL_USAGE_CONTRACT_VERSION))
        return response


def model_operation(operation: str, model: str, **kwargs) -> ModelOperation:
    return get_telemetry().model_operation(operation, model, **kwargs)


def record_model_operation(operation: str, model: str, started: float,
                           audio_seconds: Optional[float] = None,
                           error_type: Optional[str] = None) -> None:
    get_telemetry().record_model_operation(operation, model, started, audio_seconds, error_type)


def record_load(model: str, started: float, error_type: Optional[str] = None) -> None:
    get_telemetry().record_load(model, started, error_type)


def wrap_audio_stream(generator: Iterator[bytes], operation: str, model: str, sample_rate: int) -> Iterator[bytes]:
    return get_telemetry().wrap_audio_stream(generator, operation, model, sample_rate)


def wrap_usage_audio_stream(generator: Iterator[bytes], operation: str, model: str, sample_rate: int, tracker: UsageTracker, weight: float = 1.0, interval_seconds: Optional[float] = None) -> Iterator[bytes]:
    return get_telemetry().wrap_usage_audio_stream(generator, operation, model, sample_rate, tracker, weight, interval_seconds)


def start_machine_metrics_sampler(interval_seconds: Optional[float] = None) -> None:
    interval = _env_f64("SAP_MACHINE_METRICS_INTERVAL_SECONDS", 60.0) or 60.0
    if interval_seconds is not None:
        interval = interval_seconds
    if interval <= 0:
        return

    def loop():
        while True:
            try:
                record_machine_metrics()
            except Exception:
                pass
            time.sleep(max(1.0, interval))

    threading.Thread(target=loop, daemon=True, name="sap-machine-metrics").start()
