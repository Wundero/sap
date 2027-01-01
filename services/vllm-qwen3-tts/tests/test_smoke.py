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
        "voice": "vivian",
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


def test_language_normalization():
    """Gateway ISO codes map to Qwen3-TTS language names; unknown -> Auto."""
    assert serve._normalize_language(None) == "Auto"
    assert serve._normalize_language("en") == "English"
    assert serve._normalize_language("pt-br") == "Portuguese"
    assert serve._normalize_language("zh-CN") == "Chinese"
    assert serve._normalize_language("English") == "English"
    assert serve._normalize_language("ar") == "Auto"


def test_default_voice_maps_to_preset(monkeypatch):
    monkeypatch.delenv("DEFAULT_VOICE", raising=False)
    assert serve._normalize_voice("default") == "vivian"
    assert serve._normalize_voice("ryan") == "ryan"
    monkeypatch.setenv("DEFAULT_VOICE", "serena")
    assert serve._normalize_voice("default") == "serena"


def test_build_tts_prompt_customvoice(monkeypatch):
    """Prompt carries CustomVoice params and exact placeholder token length."""
    monkeypatch.setattr(serve, "_estimate_prompt_len", lambda model_path, params: 123)
    prompt = serve._build_tts_prompt("/models/qwen3-tts", "Hello", "default", "en")
    assert len(prompt["prompt_token_ids"]) == 123
    info = prompt["additional_information"]
    assert info["task_type"] == ["CustomVoice"]
    assert info["text"] == ["Hello"]
    assert info["language"] == ["English"]
    assert info["speaker"] == ["vivian"]
    assert info["instruct"] == [""]


def test_generate_with_engine_streams_pcm(monkeypatch):
    """_generate_with_engine consumes AsyncOmni outputs and yields PCM bytes."""
    import asyncio
    import types
    import numpy as np

    async def fake_generate(prompt):
        audio = np.array([0.0, 0.5, -0.5, 1.0], dtype=np.float32)
        yield types.SimpleNamespace(
            multimodal_output={"audio": [audio], "sr": [24000]},
            outputs=[],
            finished=True,
        )

    engine = types.SimpleNamespace(generate=fake_generate)
    monkeypatch.setattr(serve, "_build_tts_prompt", lambda *args: {"prompt_token_ids": [0]})

    async def collect():
        return [chunk async for chunk in serve._generate_with_engine(engine, "Hi", "vivian", "en")]

    chunks = asyncio.run(collect())
    pcm = b"".join(chunks)
    assert len(pcm) == 8  # 4 int16 samples
    assert all(len(chunk) <= 2400 for chunk in chunks)


def test_synthesize_streams_wav_header_then_pcm(monkeypatch):
    """synthesize yields RIFF header before engine chunks."""
    import asyncio
    import types
    import numpy as np

    async def fake_generate(prompt):
        yield types.SimpleNamespace(
            multimodal_output={"audio": np.array([0.25], dtype=np.float32), "sr": 24000},
            outputs=[],
            finished=True,
        )

    monkeypatch.setattr(serve, "_ensure_loaded", lambda: None)
    monkeypatch.setattr(serve, "_build_tts_prompt", lambda *args: {"prompt_token_ids": [0]})
    monkeypatch.setattr(serve, "engine", types.SimpleNamespace(generate=fake_generate))

    async def collect():
        return [chunk async for chunk in serve.synthesize("Hi", "vivian", "en", "wav")]

    chunks = asyncio.run(collect())
    assert chunks[0].startswith(b"RIFF")
    assert len(chunks[0]) == 44
    assert b"".join(chunks[1:]) == (8191).to_bytes(2, "little", signed=True)


def test_extract_audio_output_accepts_mapping_payload():
    """vLLM-Omni 0.34 returns MultimodalPayload (Mapping), not a plain dict."""
    from collections.abc import Mapping
    import types

    class FakePayload(Mapping):
        def __init__(self, data):
            self._data = data

        def __getitem__(self, key):
            return self._data[key]

        def __iter__(self):
            return iter(self._data)

        def __len__(self):
            return len(self._data)

    payload = FakePayload({"audio": [1.0], "sr": 24000})
    output = types.SimpleNamespace(multimodal_output=payload, outputs=[])
    mm, key = serve._extract_audio_output(output)
    assert mm is payload
    assert key == "audio"


def test_speech_usage_stream_reports_audio_and_final_usage(monkeypatch):
    import base64
    import json
    chunks = [b"RIFF....", b"chunk-one"]
    def fake_synthesize(text, voice, language, response_format):
        yield from chunks
    monkeypatch.setattr(serve, "synthesize", fake_synthesize)
    monkeypatch.setattr(serve, "model_loaded", True)
    response = client.post(
        "/v1/audio/speech",
        json=_speech_payload(),
        headers={"x-sap-usage-stream": "1"},
    )
    assert response.status_code == 200
    assert response.headers["content-type"].startswith("application/x-ndjson")
    assert response.headers["x-sap-usage-contract"] == "1"
    events = [json.loads(line) for line in response.text.splitlines() if line]
    audio = b"".join(base64.b64decode(e["data"]) for e in events if e["type"] == "audio")
    assert audio == b"".join(chunks)
    usage_events = [e["usage"] for e in events if e["type"] == "usage"]
    assert usage_events and usage_events[-1]["contract_version"] == 1
    assert usage_events[-1]["streaming"]["final_report"] is True
