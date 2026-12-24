"""Smoke tests for vllm-qwen3-asr without loading model weights."""
import os
import sys

import pytest
from fastapi.testclient import TestClient

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))
import serve

client = TestClient(serve.app)


def test_health_not_loaded():
    serve.model = None
    response = client.get("/health")
    assert response.status_code == 503


def test_health_loaded():
    serve.model = object()
    try:
        response = client.get("/health")
    finally:
        serve.model = None
    assert response.status_code == 200
    assert response.json() == {"status": "ok"}


def test_chat_completions_model_not_loaded():
    serve.model = None
    response = client.post(
        "/v1/chat/completions",
        json={
            "model": "qwen3-asr",
            "messages": [
                {"role": "user", "content": [{"type": "audio", "audio": "AAAA"}]}
            ],
        },
    )
    assert response.status_code == 503


def test_extract_request_reads_audio_and_language():
    audio, language = serve.extract_request(
        {
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "audio", "audio": "AAAA"},
                        {"type": "text", "text": "The language is fr."},
                    ],
                }
            ]
        }
    )
    assert audio == "AAAA"
    assert language == "French"


def test_extract_request_requires_audio():
    with pytest.raises(ValueError):
        serve.extract_request(
            {
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": "hello"}]}
                ]
            }
        )
