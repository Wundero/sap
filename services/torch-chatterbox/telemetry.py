"""Always-on metrics, W3C trace propagation and optional OTLP/Prometheus export.

The metric names, units, labels and resource attributes match
docs/observability.json and the Rust sap-telemetry crate. Exporters are off
unless configured and never block or fail requests.
"""
from __future__ import annotations

import contextlib
import contextvars
import json
import os
import secrets
import socket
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
        duration = max(0.0, time.perf_counter() - started)
        status = "error" if error_type else "ok"
        base = {"gen_ai.operation.name": operation, "gen_ai.request.model": model}
        labels = dict(base, status=status)
        if error_type:
            labels["error.type"] = error_type
            self.record_counter("sap.model.errors", dict(base, **{"error.type": error_type}))
        self.record_histogram("gen_ai.server.request.duration", labels, duration)
        if audio_seconds is not None and audio_seconds >= 0:
            self.record_counter("sap.model.audio.seconds", base, audio_seconds)
            throughput = audio_seconds / duration if duration > 0 else 0.0
            self.record_histogram("sap.model.audio.throughput", base, throughput)
        self.record_histogram("sap.model.batch.size", base, 1.0)

    def model_operation(self, operation: str, model: str) -> "ModelOperation":
        return ModelOperation(self, operation, model)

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


class ModelOperation:
    def __init__(self, telemetry: TelemetryService, operation: str, model: str):
        self.telemetry = telemetry
        self.operation = operation
        self.model = model
        self.started = time.perf_counter()
        self.audio_seconds: Optional[float] = None
        self.span = telemetry.start_span(None, f"{operation} {model}")
        self.span.set_attribute("gen_ai.operation.name", operation)
        self.span.set_attribute("gen_ai.request.model", model)
        self._token = None

    def __enter__(self) -> "ModelOperation":
        self._token = _CURRENT_TRACE.set(self.span.context())
        return self

    def set_audio_seconds(self, seconds: Optional[float]) -> None:
        self.audio_seconds = seconds

    def __exit__(self, exc_type, exc, tb) -> None:
        if self._token is not None:
            _CURRENT_TRACE.reset(self._token)
        error_type = "model_error" if exc_type else None
        self.telemetry.record_model_operation(
            self.operation, self.model, self.started, self.audio_seconds, error_type
        )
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
        return response


def model_operation(operation: str, model: str) -> ModelOperation:
    return get_telemetry().model_operation(operation, model)


def record_model_operation(operation: str, model: str, started: float,
                           audio_seconds: Optional[float] = None,
                           error_type: Optional[str] = None) -> None:
    get_telemetry().record_model_operation(operation, model, started, audio_seconds, error_type)


def record_load(model: str, started: float, error_type: Optional[str] = None) -> None:
    get_telemetry().record_load(model, started, error_type)


def wrap_audio_stream(generator: Iterator[bytes], operation: str, model: str, sample_rate: int) -> Iterator[bytes]:
    return get_telemetry().wrap_audio_stream(generator, operation, model, sample_rate)
