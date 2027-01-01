"""Smoke tests for torch-chatterbox (FastAPI TestClient, mocks chatterbox).

Chatterbox is never imported: model-loading is patched and synthesis is
mocked. Mirrors vllm-qwen3-asr/tests/test_smoke.py.
"""
import os
import struct
import sys
import types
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
    monkeypatch.setattr(serve, "engine_path", None)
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
    monkeypatch.setattr(serve, "load_model", lambda *a, **k: None)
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
    monkeypatch.setattr(serve, "engine", _FakeEngine())
    monkeypatch.setattr(serve, "engine_path", MODEL_PATH)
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
    monkeypatch.setattr(serve, "engine", _FakeEngine())
    monkeypatch.setattr(serve, "engine_path", MODEL_PATH)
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


# --- local Chatterbox API / checkpoint selection ---------------------------


def _install_fake_chatterbox(monkeypatch, from_local):
    """Install a fake ``chatterbox.mtl_tts`` module (package not installed)."""
    package = types.ModuleType("chatterbox")
    package.__path__ = []
    mtl_tts = types.ModuleType("chatterbox.mtl_tts")
    mtl_tts.ChatterboxMultilingualTTS = type(
        "ChatterboxMultilingualTTS", (), {"from_local": staticmethod(from_local)}
    )
    models = types.ModuleType("chatterbox.models")
    models.__path__ = []
    tokenizers = types.ModuleType("chatterbox.models.tokenizers")
    tokenizers.__path__ = []
    tokenizer_module = types.ModuleType("chatterbox.models.tokenizers.tokenizer")

    def _unexpected_hf_download(*args, **kwargs):
        raise AssertionError("unexpected Hugging Face download")

    tokenizer_module.hf_hub_download = _unexpected_hf_download
    tokenizers.tokenizer = tokenizer_module
    models.tokenizers = tokenizers
    package.models = models
    monkeypatch.setitem(sys.modules, "chatterbox", package)
    monkeypatch.setitem(sys.modules, "chatterbox.mtl_tts", mtl_tts)
    monkeypatch.setitem(sys.modules, "chatterbox.models", models)
    monkeypatch.setitem(sys.modules, "chatterbox.models.tokenizers", tokenizers)
    monkeypatch.setitem(
        sys.modules, "chatterbox.models.tokenizers.tokenizer", tokenizer_module
    )


class _FakeEngine:
    sr = 24000

    def __init__(self, waveform=None):
        self.waveform = waveform if waveform is not None else [[0.0, 0.5, -0.5]]
        self.calls = []

    def generate(self, text, language_id=None):
        self.calls.append((text, language_id))
        return self.waveform


def test_load_model_uses_local_api_offline(monkeypatch, tmp_path):
    """load_model imports chatterbox.mtl_tts and loads baked weights via from_local."""
    general = tmp_path / "general"
    general.mkdir()
    monkeypatch.setenv("MODEL_PATH", str(general))
    monkeypatch.setenv("FINETUNE_PATH", str(tmp_path / "finetunes"))
    engine = _FakeEngine()
    calls = []

    def from_local(ckpt_dir, device):
        calls.append((ckpt_dir, device))
        return engine

    _install_fake_chatterbox(monkeypatch, from_local)
    serve.load_model()

    assert calls == [(str(general), "cuda")]
    assert serve.engine is engine
    assert serve.engine_path == str(general)
    assert serve.model_loaded is True
    assert serve.resolve_checkpoint("ar") == str(general)


def test_load_model_prefers_staged_finetune(monkeypatch, tmp_path):
    """A staged finetune directory wins over the general checkpoint."""
    general = tmp_path / "general"
    finetune = tmp_path / "finetunes" / "hi"
    general.mkdir(parents=True)
    finetune.mkdir(parents=True)
    monkeypatch.setenv("MODEL_PATH", str(general))
    monkeypatch.setenv("FINETUNE_PATH", str(tmp_path / "finetunes"))
    calls = []

    def from_local(ckpt_dir, device):
        calls.append((ckpt_dir, device))
        return _FakeEngine()

    _install_fake_chatterbox(monkeypatch, from_local)
    serve.load_model("hi")

    assert calls == [(str(finetune), "cuda")]
    assert serve.engine_path == str(finetune)


def test_load_model_falls_back_when_finetune_absent(monkeypatch, tmp_path):
    """Without a staged finetune directory, hi falls back to the general model."""
    general = tmp_path / "general"
    general.mkdir()
    monkeypatch.setenv("MODEL_PATH", str(general))
    monkeypatch.setenv("FINETUNE_PATH", str(tmp_path / "missing-finetunes"))
    calls = []

    def from_local(ckpt_dir, device):
        calls.append((ckpt_dir, device))
        return _FakeEngine()

    _install_fake_chatterbox(monkeypatch, from_local)
    serve.load_model("hi")

    assert calls == [(str(general), "cuda")]


def test_chinese_tokenizer_reads_staged_cangjie_offline(monkeypatch, tmp_path):
    """Cangjie mapping resolves to flat staged files without Hub downloads."""
    general = tmp_path / "general"
    finetune = tmp_path / "finetunes" / "zh-cmn"
    general.mkdir(parents=True)
    finetune.mkdir(parents=True)
    cangjie = general / "Cangjie5_TC.json"
    cangjie.write_text("[]", encoding="utf-8")
    monkeypatch.setenv("MODEL_PATH", str(general))
    monkeypatch.setenv("FINETUNE_PATH", str(tmp_path / "finetunes"))
    monkeypatch.setattr(serve, "_release_engine", lambda engine: None)
    resolved = []

    def from_local(ckpt_dir, device):
        tokenizer_module = sys.modules["chatterbox.models.tokenizers.tokenizer"]
        resolved.append(tokenizer_module.hf_hub_download(
            repo_id="ResembleAI/chatterbox",
            filename="Cangjie5_TC.json",
            cache_dir=ckpt_dir,
        ))
        return _FakeEngine()

    _install_fake_chatterbox(monkeypatch, from_local)
    serve.load_model("ar")
    serve.load_model("zh-cmn")

    assert resolved == [str(cangjie), str(cangjie)]


def test_load_model_switch_releases_previous_engine(monkeypatch, tmp_path):
    """Switching checkpoints releases the old engine before loading the new one."""
    general = tmp_path / "general"
    finetune = tmp_path / "finetunes" / "hi"
    general.mkdir(parents=True)
    finetune.mkdir(parents=True)
    monkeypatch.setenv("MODEL_PATH", str(general))
    monkeypatch.setenv("FINETUNE_PATH", str(tmp_path / "finetunes"))
    engines = []

    def from_local(ckpt_dir, device):
        engine = _FakeEngine()
        engines.append(engine)
        return engine

    released = []
    monkeypatch.setattr(serve, "_release_engine", released.append)
    _install_fake_chatterbox(monkeypatch, from_local)
    serve.load_model("ar")
    serve.load_model("hi")

    assert released == [engines[0]]
    assert serve.engine is engines[1]
    assert serve.engine_path == str(finetune)


def test_load_model_fails_when_cangjie_mapping_missing(monkeypatch, tmp_path):
    """An empty Chinese converter is rejected instead of silently degrading."""
    general = tmp_path / "general"
    general.mkdir()
    monkeypatch.setenv("MODEL_PATH", str(general))
    engine = _FakeEngine()
    engine.tokenizer = types.SimpleNamespace(
        cangjie_converter=types.SimpleNamespace(word2cj={})
    )

    def from_local(ckpt_dir, device):
        return engine

    _install_fake_chatterbox(monkeypatch, from_local)
    with pytest.raises(RuntimeError, match="Cangjie"):
        serve.load_model()
    assert serve.model_loaded is False
    assert serve.engine is None


def test_load_model_failure_is_raised(monkeypatch, tmp_path):
    """A failing from_local raises and leaves the service unloaded."""
    general = tmp_path / "general"
    general.mkdir()
    monkeypatch.setenv("MODEL_PATH", str(general))

    def from_local(ckpt_dir, device):
        raise RuntimeError("bad weights")

    _install_fake_chatterbox(monkeypatch, from_local)
    with pytest.raises(RuntimeError, match="bad weights"):
        serve.load_model()
    assert serve.model_loaded is False
    assert serve.engine is None


def test_engine_language_id_strips_finetune_and_region_suffixes():
    """Chatterbox expects base language ids, never finetune/region keys."""
    assert serve._engine_language_id("pt-BR") == "pt"
    assert serve._engine_language_id("es-mx-latam") == "es"
    assert serve._engine_language_id("zh-CN") == "zh"
    assert serve._engine_language_id("hi") == "hi"
    assert serve._engine_language_id("ar") == "ar"
    assert serve._engine_language_id(None) is None


def test_waveform_to_pcm_converts_and_clips():
    """Waveform samples become little-endian signed 16-bit PCM."""
    pcm = serve._waveform_to_pcm([[[0.0, 1.0, -1.0, 2.0]]])
    assert pcm == struct.pack("<4h", 0, 32767, -32767, 32767)


def test_synthesize_calls_local_generate_and_streams_pcm_chunks(monkeypatch):
    """synthesize streams WAV header + multiple PCM chunks from generate()."""
    waveform = [[[0.0] * 3000]]
    engine = _FakeEngine(waveform=waveform)
    monkeypatch.setattr(serve, "engine", engine)
    monkeypatch.setattr(serve, "engine_path", MODEL_PATH)
    monkeypatch.setattr(serve, "model_loaded", True)

    chunks = list(serve.synthesize("hola", "agent-1", "es-mx-latam", "wav"))

    assert engine.calls == [("hola", "es")]
    assert chunks[0] == serve.wav_header(sample_rate=24000)
    pcm = b"".join(chunks[1:])
    assert len(pcm) == 3000 * 2
    assert len(chunks) > 2  # chunked at ~50 ms (1200 samples)


def test_speech_endpoint_loads_finetune_and_streams_audio(monkeypatch, tmp_path):
    """API request triggers local load of the language finetune and streams PCM."""
    general = tmp_path / "general"
    finetune = tmp_path / "finetunes" / "pt-br"
    general.mkdir(parents=True)
    finetune.mkdir(parents=True)
    monkeypatch.setenv("MODEL_PATH", str(general))
    monkeypatch.setenv("FINETUNE_PATH", str(tmp_path / "finetunes"))
    loaded_paths = []
    engine = _FakeEngine(waveform=[[0.0, 1.0]])

    def from_local(ckpt_dir, device):
        loaded_paths.append(ckpt_dir)
        return engine

    _install_fake_chatterbox(monkeypatch, from_local)
    response = client.post(
        "/v1/audio/speech",
        json=_speech_payload(input="Olá", language="pt-br"),
    )

    assert response.status_code == 200
    assert loaded_paths == [str(finetune)]
    assert engine.calls == [("Olá", "pt")]
    assert response.content[:4] == b"RIFF"
    assert response.content[44:] == struct.pack("<2h", 0, 32767)


def test_speech_switches_checkpoint_when_language_changes(monkeypatch, tmp_path):
    """A request in a different language selects and loads its own checkpoint."""
    general = tmp_path / "general"
    finetune = tmp_path / "finetunes" / "hi"
    general.mkdir(parents=True)
    finetune.mkdir(parents=True)
    monkeypatch.setenv("MODEL_PATH", str(general))
    monkeypatch.setenv("FINETUNE_PATH", str(tmp_path / "finetunes"))
    loaded_paths = []

    def from_local(ckpt_dir, device):
        loaded_paths.append(ckpt_dir)
        return _FakeEngine()

    _install_fake_chatterbox(monkeypatch, from_local)
    assert client.post(
        "/v1/audio/speech",
        json=_speech_payload(input="नमस्ते", language="hi"),
    ).status_code == 200
    assert serve.engine_path == str(finetune)

    assert client.post(
        "/v1/audio/speech",
        json=_speech_payload(input="مرحبا", language="ar"),
    ).status_code == 200
    assert serve.engine_path == str(general)
    assert loaded_paths == [str(finetune), str(general)]


def test_speech_usage_stream_reports_audio_and_final_usage(monkeypatch):
    import base64
    import json
    monkeypatch.setattr(serve, "model_loaded", True)
    monkeypatch.setattr(serve, "engine", _FakeEngine())
    monkeypatch.setattr(serve, "engine_path", MODEL_PATH)
    header = serve.wav_header()
    pcm = b"\x00\x00\x01\x00" * 64
    monkeypatch.setattr(serve, "synthesize", lambda *a, **k: iter([header, pcm]))
    response = client.post(
        "/v1/audio/speech",
        json=_speech_payload(language="en"),
        headers={"x-sap-usage-stream": "1"},
    )
    assert response.status_code == 200
    assert response.headers["content-type"].startswith("application/x-ndjson")
    assert response.headers["x-sap-usage-contract"] == "1"
    events = [json.loads(line) for line in response.text.splitlines() if line]
    audio = b"".join(base64.b64decode(e["data"]) for e in events if e["type"] == "audio")
    assert audio == header + pcm
    usage_events = [e["usage"] for e in events if e["type"] == "usage"]
    assert usage_events and usage_events[-1]["contract_version"] == 1
    assert usage_events[-1]["streaming"]["final_report"] is True
