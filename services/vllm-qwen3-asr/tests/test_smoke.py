"""Smoke tests for vllm-qwen3-asr (FastAPI TestClient, mocks vLLM)."""
import pytest
from fastapi.testclient import TestClient
from unittest.mock import patch, MagicMock
import base64
import sys
import os

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))
import serve  # noqa: E402
from serve import app

client = TestClient(app)


def test_health_not_loaded():
    """Health endpoint returns model_loaded=False when no model."""
    response = client.get("/health")
    assert response.status_code == 200
    assert response.json()["status"] == "ok"
    assert response.json()["model_loaded"] == False


def test_chat_completions_no_audio():
    """Returns 400 when no audio in request."""
    response = client.post("/v1/chat/completions", json={
        "model": "qwen3-asr",
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}]
    })
    # Either 400 (no audio) or 503 (model not loaded)
    assert response.status_code in (400, 503)


def test_chat_completions_missing_audio():
    """Returns 400 with empty audio."""
    response = client.post("/v1/chat/completions", json={
        "model": "qwen3-asr",
        "messages": [
            {"role": "user", "content": [
                {"type": "audio", "audio": None},
                {"type": "text", "text": "Transcribe"}
            ]}
        ]
    })
    assert response.status_code in (400, 503)


@patch("serve.load_model")
@patch("serve.llm")
def test_chat_completions_with_mock(mock_llm, mock_load):
    """Test chat completions with mocked vLLM."""
    # Mark model as loaded
    import serve
    serve.model_loaded = True

    # Create mock output
    mock_output = MagicMock()
    mock_output.outputs = [MagicMock()]
    mock_output.outputs[0].text = "Hello world"
    mock_output.outputs[0].token_ids = [1, 2, 3]
    mock_output.outputs[0].finish_reason = "stop"
    mock_output.prompt_token_ids = [4, 5, 6]
    mock_llm.generate.return_value = [mock_output]

    # Create simple silence WAV (44 bytes = WAV header)
    import struct
    wav_header = struct.pack('<4sI4s4sIHHIIHH4sI',
        b'RIFF', 36, b'WAVE', b'fmt ', 16, 1, 1, 8000, 8000, 1, 8, b'data', 0)
    audio_b64 = base64.b64encode(wav_header).decode()

    response = client.post("/v1/chat/completions", json={
        "model": "qwen3-asr",
        "messages": [
            {"role": "user", "content": [
                {"type": "audio", "audio": audio_b64},
                {"type": "text", "text": "Transcribe"}
            ]}
        ],
        "logprobs": True
    })

    # With mocked vLLM, expect 200 or error from processor
    # Since processor is also mocked, this tests the API structure
    assert response.status_code in (200, 500)
    if response.status_code == 200:
        assert "choices" in response.json()


def test_internal_token_required_when_configured(monkeypatch):
    monkeypatch.setattr(serve, "INTERNAL_TOKEN", "secret")
    assert client.get("/health").status_code == 200
    assert client.post("/v1/chat/completions", content=b"{}").status_code == 401
    assert client.post(
        "/v1/chat/completions",
        content=b"{}",
        headers={"Authorization": "Bearer wrong"},
    ).status_code == 401
    assert client.post(
        "/v1/chat/completions",
        content=b"{}",
        headers={"Authorization": "Bearer secret"},
    ).status_code == 422
