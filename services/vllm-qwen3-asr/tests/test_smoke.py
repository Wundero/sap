"""Smoke tests for vllm-qwen3-asr without loading model weights."""
import math
import os
import sys
import types

import pytest
from fastapi.testclient import TestClient

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))
import serve  # noqa: E402

client = TestClient(serve.app)


class FakeScalar:
    def __init__(self, value):
        self.value = value

    def item(self):
        return self.value

    def __int__(self):
        return int(self.value)


class FakeArray:
    def __init__(self, data):
        self.data = data

    @property
    def shape(self):
        def dims(value):
            if isinstance(value, list):
                return (len(value),) + (dims(value[0]) if value else ())
            return ()

        return dims(self.data)

    def float(self):
        return self

    def _get(self, data, key):
        if isinstance(key, tuple):
            if not key:
                return data
            head, rest = key[0], key[1:]
            if isinstance(head, int):
                return self._get(data[head], rest)
            if isinstance(head, slice):
                return [self._get(item, rest) for item in data[head]]
        if isinstance(key, int):
            return data[key]
        if isinstance(key, slice):
            return data[key]
        raise TypeError(f"unsupported key {key!r}")

    def __getitem__(self, key):
        result = self._get(self.data, key)
        if isinstance(result, list):
            return FakeArray(result)
        return FakeScalar(result)


class FakeInputs(dict):
    def to(self, *_args, **_kwargs):
        return self


class FakeTokenizer:
    eos_token_id = None

    def decode(self, token_ids, skip_special_tokens=False):
        return {0: " hel", 1: "lo"}.get(token_ids[0], "")

    def batch_decode(self, *_args, **_kwargs):
        return ["hello"]


class FakeInnerModel:
    device = "cpu"
    dtype = "float32"

    def generate(self, **_kwargs):
        return types.SimpleNamespace(
            sequences=FakeArray([[1, 2, 3, 0, 1]]),
            scores=[FakeArray([[-0.1, -2.0]]), FakeArray([[-1.0, -0.2]])],
        )


class FakeProcessor:
    def __init__(self, tokenizer):
        self.tokenizer = tokenizer

    def __call__(self, **_kwargs):
        return FakeInputs({"input_ids": FakeArray([[1, 2, 3]])})


class FakeModel:
    def __init__(self):
        self.tokenizer = FakeTokenizer()
        self.processor = FakeProcessor(self.tokenizer)
        self.model = FakeInnerModel()
        self.max_new_tokens = 1024
        self.force_language = None
        self.context = None

    def _build_text_prompt(self, context="", force_language=None):
        self.context = context
        self.force_language = force_language
        return context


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
    audio, language, context = serve.extract_request(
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
    assert context == ""


def test_extract_request_collects_prompt_and_keyterms_as_context():
    long_prompt = "p" * 600
    audio, language, context = serve.extract_request(
        {
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "audio", "audio": "AAAA"},
                        {"type": "text", "text": "Transcribe the audio."},
                        {"type": "text", "text": long_prompt},
                        {
                            "type": "text",
                            "text": "Use these key terms for guidance: CBT,see BT",
                        },
                    ],
                }
            ]
        }
    )
    assert audio == "AAAA"
    assert language is None
    assert long_prompt in context
    assert "Use these key terms for guidance: CBT,see BT" in context


def test_extract_request_requires_audio():
    with pytest.raises(ValueError):
        serve.extract_request(
            {
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": "hello"}]}
                ]
            }
        )


def test_extract_request_maps_non_french_language_hints():
    for hint, expected in [
        ("es", "Spanish"),
        ("de", "German"),
        ("pt-BR", "Portuguese"),
        ("zh-CN", "Chinese"),
        ("cmn", "Chinese"),
        ("yue", "Cantonese"),
        ("fil", "Filipino"),
        ("tl-PH", "Filipino"),
        ("fa", "Persian"),
        ("mk", "Macedonian"),
        ("Indonesian", "Indonesian"),
    ]:
        _, language, _ = serve.extract_request(
            {
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "audio", "audio": "AAAA"},
                            {"type": "text", "text": f"The language is {hint}."},
                        ],
                    }
                ]
            }
        )
        assert language == expected, hint


def test_every_qwen_language_is_mapped():
    expected = {
        "Arabic",
        "Cantonese",
        "Chinese",
        "Czech",
        "Danish",
        "Dutch",
        "English",
        "Filipino",
        "Finnish",
        "French",
        "German",
        "Greek",
        "Hindi",
        "Hungarian",
        "Indonesian",
        "Italian",
        "Japanese",
        "Korean",
        "Macedonian",
        "Malay",
        "Persian",
        "Polish",
        "Portuguese",
        "Romanian",
        "Russian",
        "Spanish",
        "Swedish",
        "Thai",
        "Turkish",
        "Vietnamese",
    }
    assert set(serve.LANGUAGE_CODES.values()) == expected
    assert len(serve.LANGUAGE_CODES) == 32
    for code, name in serve.LANGUAGE_CODES.items():
        assert serve.language_name(code) == name
        assert serve.language_name(code.upper()) == name
    for name in expected:
        assert serve.language_name(name) == name
        assert serve.language_name(name.lower()) == name


def test_extract_request_rejects_unsupported_language_hint():
    with pytest.raises(ValueError, match="unsupported language"):
        serve.extract_request(
            {
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "audio", "audio": "AAAA"},
                            {"type": "text", "text": "The language is zz."},
                        ],
                    }
                ]
            }
        )


def test_extract_request_allows_auto_detection_without_hint():
    audio, language, _ = serve.extract_request(
        {
            "messages": [
                {"role": "user", "content": [{"type": "audio", "audio": "AAAA"}]}
            ]
        }
    )
    assert audio == "AAAA"
    assert language is None


def stub_inference(monkeypatch, parse_asr_output):
    fake_torch = types.ModuleType("torch")

    def log_softmax(values, dim=-1):
        assert dim == -1
        logits = values.data
        largest = max(logits)
        total = sum(math.exp(value - largest) for value in logits)
        return FakeArray(
            [value - largest - math.log(total) for value in logits]
        )

    fake_torch.log_softmax = log_softmax
    qwen = types.ModuleType("qwen_asr")
    qwen.parse_asr_output = parse_asr_output
    inference = types.ModuleType("qwen_asr.inference")
    inference.__path__ = []
    qwen3 = types.ModuleType("qwen_asr.inference.qwen3_asr")
    qwen3.normalize_audios = lambda audio: [audio]
    qwen.inference = inference
    inference.qwen3_asr = qwen3
    monkeypatch.setitem(sys.modules, "torch", fake_torch)
    monkeypatch.setitem(sys.modules, "qwen_asr", qwen)
    monkeypatch.setitem(sys.modules, "qwen_asr.inference", inference)
    monkeypatch.setitem(sys.modules, "qwen_asr.inference.qwen3_asr", qwen3)
    monkeypatch.setattr(serve, "decode_audio", lambda _: ([0.0], 16000))
    fake_model = FakeModel()
    monkeypatch.setattr(serve, "model", fake_model)
    return fake_model



def test_language_code_maps_names_and_codes():
    assert serve.language_code("French") == "fr"
    assert serve.language_code(" fr ") == "fr"
    assert serve.language_code("Cantonese") == "yue"
    assert serve.language_code("English") == "en"
    assert serve.language_code("") is None
    assert serve.language_code("Klingon") is None
    assert serve.language_code(None) is None


def test_transcribe_returns_text_and_logprobs(monkeypatch):
    fake_model = stub_inference(
        monkeypatch,
        lambda decoded, user_language=None: (user_language, decoded.strip()),
    )

    text, language, logprobs = serve.transcribe(
        "AAAA",
        "German",
        "A board meeting.\nUse these key terms for guidance: alpha",
    )

    assert text == "hello"
    assert language == "de"
    assert (
        fake_model.context
        == "A board meeting.\nUse these key terms for guidance: alpha"
    )
    assert fake_model.force_language == "German"
    assert [entry["token"] for entry in logprobs] == [" hel", "lo"]
    first = [-0.1, -2.0]
    first_total = sum(math.exp(value) for value in first)
    assert math.isclose(
        logprobs[0]["logprob"],
        -0.1 - math.log(first_total),
        rel_tol=1e-9,
    )
    second = [-1.0, -0.2]
    second_total = sum(math.exp(value) for value in second)
    assert math.isclose(
        logprobs[1]["logprob"],
        -0.2 - math.log(second_total),
        rel_tol=1e-9,
    )
    assert logprobs[0]["top_logprobs"] == []


def test_transcribe_returns_detected_language(monkeypatch):
    fake_model = stub_inference(
        monkeypatch,
        lambda decoded, user_language=None: (
            user_language or "French",
            "bonjour",
        ),
    )

    text, language, _ = serve.transcribe("AAAA", None)

    assert text == "bonjour"
    assert language == "fr"
    assert fake_model.force_language is None


def test_chat_completions_returns_text_and_logprobs(monkeypatch):
    serve.model = object()
    seen = {}

    def fake_transcribe(audio, language, context=""):
        seen["audio"] = audio
        seen["language"] = language
        seen["context"] = context
        return (
            "bonjour",
            "fr",
            [{"token": " bon", "logprob": -0.2, "top_logprobs": []}],
        )

    monkeypatch.setattr(serve, "transcribe", fake_transcribe)
    try:
        response = client.post(
            "/v1/chat/completions",
            json={
                "model": "qwen3-asr",
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "audio", "audio": "AAAA"},
                            {"type": "text", "text": "The language is fr."},
                            {"type": "text", "text": "A board meeting."},
                            {
                                "type": "text",
                                "text": "Use these key terms for guidance: alpha,beta",
                            },
                        ],
                    }
                ],
            },
        )
    finally:
        serve.model = None

    assert response.status_code == 200
    assert seen == {
        "audio": "AAAA",
        "language": "French",
        "context": "A board meeting.\nUse these key terms for guidance: alpha,beta",
    }
    body = response.json()
    assert body["language"] == "fr"
    assert body["choices"][0]["message"]["content"] == "bonjour"
    assert body["choices"][0]["logprobs"] == [
        {"token": " bon", "logprob": -0.2, "top_logprobs": []}
    ]


def test_internal_token_required_when_configured(monkeypatch):
    monkeypatch.setattr(serve, "INTERNAL_TOKEN", "secret")
    serve.model = object()
    try:
        assert client.get("/health").status_code == 200
        assert (
            client.post("/v1/chat/completions", content=b"{}").status_code == 401
        )
        assert (
            client.post(
                "/v1/chat/completions",
                content=b"{}",
                headers={"Authorization": "Bearer wrong"},
            ).status_code
            == 401
        )
        assert (
            client.post(
                "/v1/chat/completions",
                content=b"{}",
                headers={"Authorization": "Bearer secret"},
            ).status_code
            == 400
        )
    finally:
        serve.model = None
