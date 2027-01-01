"""Telemetry contract, privacy guard and propagation tests."""
import json
import time
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

import telemetry


def _make_service(**overrides):
    config = {
        "service_name": "test-model",
        "service_role": "model",
        "instance_id": "replica-a",
    }
    config.update(overrides)
    return telemetry.TelemetryService(config)


def test_python_metrics_match_shared_contract():
    root = Path(__file__).resolve().parents[3]
    contract = json.loads((root / "docs" / "observability.json").read_text())
    assert telemetry.METRICS == contract["metrics"]
    files = [
        root / "services" / name / "telemetry.py"
        for name in ("vllm-qwen3-asr", "vllm-qwen3-tts", "torch-chatterbox")
    ]
    assert len({path.read_text() for path in files}) == 1
    assert set(contract["resource_attributes"]) == set(telemetry.RESOURCE_ATTRIBUTE_KEYS)


def test_guard_rejects_disallowed_labels_and_sensitive_attributes():
    service = _make_service()
    service.record_counter(
        "sap.jobs.completed",
        {"queue": "default", "work_kind": "transcribe", "tenant_id": "leak"},
    )
    service.record_histogram(
        "http.server.request.duration",
        {"http.request.method": "GET", "http.route": "/health", "http.response.status_code": "200"},
        0.2,
    )
    points = service.snapshot()
    completed = [p for p in points if p["metric"] == "sap.jobs.completed"]
    assert completed == []
    http = [p for p in points if p["metric"] == "http.server.request.duration"]
    assert len(http) == 1
    assert "tenant_id" not in http[0]["labels"]
    assert telemetry.disallowed_label_key("user_ref")
    assert telemetry.disallowed_label_key("recording_id")
    assert telemetry.sensitive_attribute_key("transcript")
    span = service.start_span(None, "test")
    span.set_attribute("prompt", "secret")
    span.set_attribute("speaker_name", "secret")
    span.set_attribute("http.route", "/health")
    span.end("ok")
    exported = service.take_spans()
    assert exported[0].attributes == {"http.route": "/health"}


def test_http_middleware_propagates_traceparent_and_records_metrics():
    service = _make_service()
    telemetry._GLOBAL = service
    app = FastAPI()

    @app.get("/ping")
    async def ping():
        return {"ok": True}

    telemetry.instrument_app(app, "test-model")
    client = TestClient(app)
    response = client.get(
        "/ping",
        headers={"traceparent": "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"},
    )
    assert response.status_code == 200
    spans = service.take_spans()
    assert len(spans) == 1
    assert spans[0].ctx.trace_id == "4bf92f3577b34da6a3ce929d0e0e4736"
    assert spans[0].parent_span_id == "00f067aa0ba902b7"
    assert spans[0].attributes["http.response.status_code"] == 200
    points = service.snapshot()
    durations = [p for p in points if p["metric"] == "http.server.request.duration"]
    assert len(durations) == 1
    assert durations[0]["labels"]["http.route"] == "/ping"
    active = [p for p in points if p["metric"] == "http.server.active_requests"]
    assert active[0]["current"]["sum"] == 0.0


def test_model_operation_and_stream_wrapper_record_audio_metrics():
    service = _make_service()
    telemetry._GLOBAL = service
    started = time.perf_counter()
    service.record_model_operation("transcribe", "qwen3-asr", started, 2.0)
    with service.model_operation("transcribe", "qwen3-asr") as operation:
        operation.set_audio_seconds(1.0)
    try:
        with service.model_operation("transcribe", "qwen3-asr"):
            raise RuntimeError("boom")
    except RuntimeError:
        pass
    header = b"RIFF" + b"0" * 40
    pcm = b"\x00\x00" * 2400
    chunks = list(service.wrap_audio_stream(iter([header, pcm]), "synthesize", "chatterbox", 24000))
    assert b"".join(chunks) == header + pcm
    rows = service.take_minute_summaries()
    audio = [row for row in rows if row["metric"] == "sap.model.audio.seconds"]
    assert audio and audio[0]["sum"] >= 3.0
    errors = [row for row in rows if row["metric"] == "sap.model.errors"]
    assert errors and errors[0]["count"] == 1
    spans = service.take_spans()
    assert any(span.status == 2 for span in spans)
    assert all(
        key not in {"transcript", "prompt", "speaker_name", "user_ref"}
        for span in spans
        for key in span.attributes
    )


def test_prometheus_rendering_sanitizes_metric_names():
    service = _make_service()
    service.record_histogram(
        "http.server.request.duration",
        {"http.request.method": "GET", "http.route": "/health", "http.response.status_code": "200"},
        0.1,
    )
    text = service.render_prometheus()
    assert "http_server_request_duration_bucket" in text
    assert 'http_route="/health"' in text
    assert "tenant" not in text


def test_exporters_off_by_default_and_failed_export_does_not_block():
    service = _make_service()
    assert service.start_exporters() is False
    service = _make_service(
        otlp_endpoint="http://127.0.0.1:1",
        otlp_traces=True,
        otlp_metrics=True,
        export_interval=0.05,
        otlp_timeout=0.05,
    )
    assert service.start_exporters() is True
    started = time.perf_counter()
    for _ in range(100):
        service.record_histogram(
            "http.server.request.duration",
            {"http.request.method": "GET", "http.route": "/x", "http.response.status_code": "200"},
            0.01,
        )
        span = service.start_span(None, "work")
        span.end("ok")
    assert time.perf_counter() - started < 0.5


def test_model_usage_contract_fields_and_tracker_batching():
    root = Path(__file__).resolve().parents[3]
    contract = json.loads((root / "docs" / "model-usage-contract.json").read_text())
    assert telemetry.MODEL_USAGE_CONTRACT_VERSION == contract["contract_version"]
    service = _make_service()
    report = telemetry.estimate_usage_report("transcribe", "m", time.perf_counter(), 1.0)
    assert set(contract["fields"]).issubset(report.keys())
    assert report["contract_version"] == 1
    assert report["audio_seconds"] == 1.0

    tracker = telemetry.UsageTracker(2.0, 1.0, 1, 0.5, True, "audio_seconds")
    start = 100.0
    first = tracker.begin(1.0, 5.0, now=start)
    second = tracker.begin(3.0, 0.0, now=start)
    first_report = tracker.finish(first, "transcribe", "m", audio_seconds=1.0, now=start + 4.0)
    second_report = tracker.finish(second, "transcribe", "m", audio_seconds=3.0, now=start + 4.0)
    assert first_report["batch_size"] == 2
    assert second_report["batch_size"] == 2
    assert abs(first_report["gpu_seconds"] - 0.5) < 0.05
    assert abs(second_report["gpu_seconds"] - 1.5) < 0.05
    assert first_report["queue_seconds"] == 5.0
    assert first_report["batch_share"] <= 0.5
    assert set(contract["fields"]).issubset(first_report.keys())


def test_cpu_only_reports_zero_gpu_and_idle_memory_is_separate():
    tracker = telemetry.UsageTracker(4.0, 2.0, 0, 1.0, False, "requests")
    start = 50.0
    tracker.idle_snapshot(now=start)
    ticket = tracker.begin(1.0, 0.0, now=start + 2.0)
    report = tracker.finish(ticket, "transcribe", "m", audio_seconds=1.0, now=start + 4.0)
    idle = tracker.idle_snapshot(now=start + 4.0)
    assert report["gpu_seconds"] == 0.0
    assert report["gpu_memory_gb_seconds"] == 0.0
    assert report["gpu_device_count"] == 0
    assert report["qualities"]["gpu_seconds"] == "measured"
    assert idle["idle_seconds"] >= 1.9
    assert idle["idle_model_ram_gb_seconds"] >= 7.5


def test_streaming_usage_reports_audio_and_incremental_usage():
    service = _make_service()
    telemetry._GLOBAL = service
    tracker = telemetry.UsageTracker(1.0, 0.0, 0, 1.0, False, "characters")
    header = b"RIFF" + b"0" * 40
    pcm = b"\x00\x00" * 2400
    chunks = list(service.wrap_usage_audio_stream(
        iter([header, pcm]), "synthesize", "tts", 24000, tracker, weight=10.0, interval_seconds=0.0
    ))
    events = [json.loads(chunk) for chunk in chunks]
    assert events[0]["type"] == "audio"
    assert any(event["type"] == "usage" and event["usage"]["streaming"]["final_report"] for event in events)
    usage = next(event["usage"] for event in reversed(events) if event["type"] == "usage")
    assert usage["operation"] == "synthesize"
    assert usage["batch_basis"] == "characters"
    assert "gpu_seconds" in usage and "ram_gb_seconds" in usage
