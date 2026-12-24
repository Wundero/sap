"""Smoke tests for vllm-qwen3-tts (FastAPI TestClient, mocks vLLM-Omni).

Never imports vllm/vllm-omni — runs with fastapi + pytest only.
"""
import os
import sys

import pytest
from fastapi.testclient import TestClient

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))
import serve  # noqa: E402

client = TestClient(serve.app)


def _speech_payload(**overrides):
    payload = {
        "model": "qwen3-tts",
        "input": "Hello, world!",
        "voice": "qwen3-tts-xiaoqi",
        "response_format": "wav",
    }
    payload.update(overrides)
    return payload


def test_health_not_loaded(monkeypatch):
    """Health endpoint returns model_loaded=False before any load."""
    monkeypatch.setattr(serve, "model_loaded", False)
    response = client.get("/health")
    assert response.status_code == 200
    assert response.json() == {"status": "ok", "model_loaded": False}


def test_health_after_load(monkeypatch):
    """Health endpoint reflects model_loaded=True after a successful load."""
    monkeypatch.setattr(serve, "model_loaded", True)
    response = client.get("/health")
    assert response.status_code == 200
    assert response.json() == {"status": "ok", "model_loaded": True}


def test_reference_audio_rejected_422(monkeypatch):
    """Voice cloning is fully unexposed: reference_audio → 422, no synthesis."""
    def explode_synthesize(*args, **kwargs):
        raise AssertionError("synthesize must never be called for a cloning request")

    monkeypatch.setattr(serve, "synthesize", explode_synthesize)
    monkeypatch.setattr(serve, "model_loaded", True)

    response = client.post(
        "/v1/audio/speech",
        json=_speech_payload(reference_audio="<base64-cloning-audio>"),
    )
    assert response.status_code == 422


def test_unknown_field_rejected_422(monkeypatch):
    """Any unknown field (not just reference_audio) is rejected with 422."""
    monkeypatch.setattr(serve, "model_loaded", True)
    response = client.post("/v1/audio/speech", json=_speech_payload(bogus=1))
    assert response.status_code == 422


def test_missing_input_rejected(monkeypatch):
    """Missing input → 422 (pydantic required field)."""
    monkeypatch.setattr(serve, "model_loaded", True)
    payload = _speech_payload()
    del payload["input"]
    response = client.post("/v1/audio/speech", json=payload)
    assert response.status_code == 422


@pytest.mark.parametrize("empty_input", ["", "   "])
def test_empty_input_rejected(empty_input, monkeypatch):
    """Empty/whitespace input → 400 with a clear detail message."""
    monkeypatch.setattr(serve, "model_loaded", True)
    response = client.post(
        "/v1/audio/speech",
        json=_speech_payload(input=empty_input),
    )
    assert response.status_code == 400
    assert "input" in response.json()["detail"]


def test_model_not_loaded_returns_503(monkeypatch):
    """Model load failing → 503 before any synthesis."""
    monkeypatch.setattr(serve, "load_model", lambda: None)  # no-op load
    monkeypatch.setattr(serve, "engine", None)
    monkeypatch.setattr(serve, "model_loaded", False)

    response = client.post("/v1/audio/speech", json=_speech_payload())
    assert response.status_code == 503


def test_speech_streams_mocked_audio(monkeypatch):
    """Mocked synthesis streams chunks: 200, audio/* content type, full body."""
    chunks = [b"RIFF....", b"chunk-one", b"chunk-two"]

    def fake_synthesize(text, voice, language, response_format):
        assert text == "Hello, world!"
        yield from chunks

    monkeypatch.setattr(serve, "synthesize", fake_synthesize)
    monkeypatch.setattr(serve, "model_loaded", True)

    response = client.post("/v1/audio/speech", json=_speech_payload())
    assert response.status_code == 200
    assert response.headers["content-type"].startswith("audio/")
    body = b"".join(response.iter_bytes())
    assert body == b"".join(chunks)


def test_unknown_path_404():
    """Unknown path → 404."""
    response = client.post("/v1/audio/nonexistent", json=_speech_payload())
    assert response.status_code == 404


def test_wrong_method_405():
    """Wrong method on an existing path → 405."""
    response = client.get("/v1/audio/speech")
    assert response.status_code == 405


def test_wav_header_valid():
    """wav_header() returns a 44-byte RIFF/WAVE header."""
    header = serve.wav_header()
    assert isinstance(header, bytes)
    assert len(header) == 44
    assert header.startswith(b"RIFF")
    assert b"WAVE" in header
    assert header[36:40] == b"data"


def test_wav_header_custom_rate():
    """wav_header() stays 44 bytes with custom sample rate."""
    header = serve.wav_header(sample_rate=16000, channels=1, bits=16)
    assert len(header) == 44
    assert header.startswith(b"RIFF")


def test_internal_token_required_when_configured(monkeypatch):
    monkeypatch.setattr(serve, "INTERNAL_TOKEN", "secret")
    assert client.get("/health").status_code == 200
    assert client.post("/v1/audio/speech", content=b"{}").status_code == 401
    assert client.post(
        "/v1/audio/speech",
        content=b"{}",
        headers={"Authorization": "Bearer wrong"},
    ).status_code == 401
    assert client.post(
        "/v1/audio/speech",
        content=b"{}",
        headers={"Authorization": "Bearer secret"},
    ).status_code == 422
