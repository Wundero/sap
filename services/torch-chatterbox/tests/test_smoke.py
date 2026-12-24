"""Smoke tests for torch-chatterbox (FastAPI TestClient, mocks chatterbox).

Chatterbox is never imported: model-loading is patched and synthesis is
mocked. Mirrors vllm-qwen3-asr/tests/test_smoke.py.
"""
import os
import sys
from unittest.mock import MagicMock

import pytest
from fastapi.testclient import TestClient

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))

import serve  # noqa: E402

client = TestClient(serve.app)

MODEL_PATH = "/tmp/test-models/chatterbox-multilingual-v3"
FINETUNE_PATH = "/tmp/test-models/chatterbox-finetunes"


@pytest.fixture(autouse=True)
def _reset_service_state(monkeypatch):
    """Reset module globals + env before every test."""
    monkeypatch.setattr(serve, "model_loaded", False)
    monkeypatch.setattr(serve, "engine", None)
    monkeypatch.setenv("MODEL_PATH", MODEL_PATH)
    monkeypatch.setenv("FINETUNE_PATH", FINETUNE_PATH)
    yield


def _speech_payload(**overrides):
    payload = {
        "model": "chatterbox",
        "input": "hello world",
        "voice": "agent-1",
    }
    payload.update(overrides)
    return payload


# --- health ---------------------------------------------------------------


def test_health_not_loaded():
    """Health endpoint returns model_loaded=False when no model."""
    response = client.get("/health")
    assert response.status_code == 200
    assert response.json()["status"] == "ok"
    assert response.json()["model_loaded"] is False


def test_health_loaded(monkeypatch):
    """Health endpoint reflects model_loaded=True."""
    monkeypatch.setattr(serve, "model_loaded", True)
    response = client.get("/health")
    assert response.status_code == 200
    assert response.json()["model_loaded"] is True


# --- checkpoint_for (finetune preference) ----------------------------------


def test_checkpoint_for_hi_prefers_finetune():
    """hi -> hi finetune under FINETUNE_PATH, not the general checkpoint."""
    path = serve.checkpoint_for("hi")
    assert path.startswith(FINETUNE_PATH)
    assert path.endswith("hi")
    assert path != MODEL_PATH


def test_checkpoint_for_pt_region_finetunes():
    """pt-br -> pt-br finetune; pt-PT (case-insensitive) -> pt-pt finetune."""
    assert serve.checkpoint_for("pt-br") == os.path.join(FINETUNE_PATH, "pt-br")
    assert serve.checkpoint_for("pt-PT") == os.path.join(FINETUNE_PATH, "pt-pt")


def test_checkpoint_for_normalizes_zh_and_es_aliases():
    """Region variants normalize onto the exact finetune keys."""
    assert serve.checkpoint_for("zh-CN") == os.path.join(FINETUNE_PATH, "zh-cmn")
    assert serve.checkpoint_for("es-mx") == os.path.join(FINETUNE_PATH, "es-mx-latam")


def test_checkpoint_for_no_finetune_uses_general():
    """ar (no finetune) -> general MODEL_PATH."""
    assert serve.checkpoint_for("ar") == MODEL_PATH


def test_checkpoint_for_none_uses_general():
    """None language -> general MODEL_PATH."""
    assert serve.checkpoint_for(None) == MODEL_PATH


# --- errors ----------------------------------------------------------------


def test_speech_empty_input_returns_400():
    """Empty input -> 400, before any model load is attempted."""
    response = client.post("/v1/audio/speech",
                           json=_speech_payload(input="   "))
    assert response.status_code == 400


def test_speech_model_unloaded_returns_503(monkeypatch):
    """Valid request with unloadable model -> 503."""
    monkeypatch.setattr(serve, "load_model", lambda: None)
    response = client.post("/v1/audio/speech", json=_speech_payload())
    assert response.status_code == 503


def test_speech_rejects_reference_audio(monkeypatch):
    """reference_audio (voice cloning) -> 4xx, synthesize never called."""
    synthesize_mock = MagicMock()
    monkeypatch.setattr(serve, "synthesize", synthesize_mock)
    response = client.post("/v1/audio/speech",
                           json=_speech_payload(reference_audio="base64=="))
    assert 400 <= response.status_code < 500
    synthesize_mock.assert_not_called()


def test_speech_rejects_unknown_field(monkeypatch):
    """Unknown field -> 422 (extra='forbid'), synthesize never called."""
    synthesize_mock = MagicMock()
    monkeypatch.setattr(serve, "synthesize", synthesize_mock)
    response = client.post("/v1/audio/speech", json=_speech_payload(bogus=1))
    assert response.status_code == 422
    synthesize_mock.assert_not_called()


# --- streaming audio -------------------------------------------------------


def test_speech_streams_audio_from_mocked_synthesize(monkeypatch):
    """Mocked synthesize -> 200 with WAV header + PCM chunks streamed."""
    monkeypatch.setattr(serve, "model_loaded", True)
    header = serve.wav_header()
    pcm = b"\x00\x00\x01\x00" * 64

    def fake_synthesize(text, voice, language, response_format):
        yield header
        yield pcm

    monkeypatch.setattr(serve, "synthesize", fake_synthesize)
    response = client.post("/v1/audio/speech",
                           json=_speech_payload(language="ar"))
    assert response.status_code == 200
    assert response.headers["content-type"].startswith("audio/wav")
    assert response.content[:4] == b"RIFF"
    assert b"WAVE" in response.content[:12]
    assert len(response.content) == len(header) + len(pcm)


def test_speech_ogg_media_type(monkeypatch):
    """response_format='ogg' -> Content-Type audio/ogg."""
    monkeypatch.setattr(serve, "model_loaded", True)
    monkeypatch.setattr(serve, "synthesize",
                        lambda *a, **k: iter([serve.wav_header()]))
    response = client.post("/v1/audio/speech",
                           json=_speech_payload(response_format="ogg"))
    assert response.status_code == 200
    assert response.headers["content-type"].startswith("audio/ogg")


# --- wav_header ------------------------------------------------------------


def test_wav_header_is_44_byte_riff_wave():
    """wav_header() -> exactly 44 bytes, RIFF + WAVE markers."""
    header = serve.wav_header()
    assert len(header) == 44
    assert header.startswith(b"RIFF")
    assert b"WAVE" in header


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
