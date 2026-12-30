"""Smoke tests for vllm-qwen3-asr without loading model weights."""
import contextlib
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
    def __init__(self, tokenizer, detected_language="German"):
        self.tokenizer = tokenizer
        self.detected_language = detected_language
        self.request = None

    def apply_transcription_request(self, **kwargs):
        self.request = kwargs
        return FakeInputs({"input_ids": FakeArray([[1, 2, 3]])})

    def parse_output(self, decoded):
        return {
            "language": self.detected_language,
            "transcription": decoded.strip(),
        }


class FakeModel:
    device = "cpu"
    dtype = "float32"

    def __init__(self):
        self.inner = FakeInnerModel()
        self.generate_kwargs = None

    def generate(self, **kwargs):
        self.generate_kwargs = kwargs
        return self.inner.generate(**kwargs)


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


def test_language_code_maps_names_and_codes():
    assert serve.language_code("French") == "fr"
    assert serve.language_code(" fr ") == "fr"
    assert serve.language_code("Cantonese") == "yue"
    assert serve.language_code("English") == "en"
    assert serve.language_code("") is None
    assert serve.language_code("Klingon") is None
    assert serve.language_code(None) is None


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
    audio, language, context = serve.extract_request(
        {
            "messages": [
                {"role": "user", "content": [{"type": "audio", "audio": "AAAA"}]}
            ]
        }
    )
    assert audio == "AAAA"
    assert language is None
    assert context == ""


def test_transcribe_returns_text_and_logprobs(monkeypatch):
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
    monkeypatch.setitem(sys.modules, "torch", fake_torch)
    monkeypatch.setattr(serve, "decode_audio", lambda _: ([0.0], 16000))
    fake_model = FakeModel()
    fake_processor = FakeProcessor(FakeTokenizer())
    monkeypatch.setattr(serve, "model", fake_model)
    monkeypatch.setattr(serve, "processor", fake_processor)

    context = "A board meeting.\nUse these key terms for guidance: alpha"
    text, language, logprobs = serve.transcribe("AAAA", "German", context)

    assert text == "hello"
    assert language == "de"
    assert fake_processor.request["language"] == "German"
    assert fake_processor.request["audio"] == [0.0]
    assert fake_processor.request["prompt"] == context
    assert fake_model.generate_kwargs["return_dict_in_generate"] is True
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
    fake_torch = types.ModuleType("torch")
    fake_torch.log_softmax = lambda values, dim=-1: FakeArray(
        [0.0 for _ in values.data]
    )
    monkeypatch.setitem(sys.modules, "torch", fake_torch)
    monkeypatch.setattr(serve, "decode_audio", lambda _: ([0.0], 16000))
    monkeypatch.setattr(serve, "model", FakeModel())
    monkeypatch.setattr(
        serve,
        "processor",
        FakeProcessor(FakeTokenizer(), detected_language="French"),
    )

    text, language, _ = serve.transcribe("AAAA", None)

    assert text == "hello"
    assert language == "fr"


def test_transcribe_falls_back_to_requested_language(monkeypatch):
    fake_torch = types.ModuleType("torch")
    fake_torch.log_softmax = lambda values, dim=-1: FakeArray(
        [0.0 for _ in values.data]
    )
    monkeypatch.setitem(sys.modules, "torch", fake_torch)
    monkeypatch.setattr(serve, "decode_audio", lambda _: ([0.0], 16000))
    monkeypatch.setattr(serve, "model", FakeModel())
    monkeypatch.setattr(
        serve,
        "processor",
        FakeProcessor(FakeTokenizer(), detected_language=None),
    )

    text, language, _ = serve.transcribe("AAAA", "German")

    assert text == "hello"
    assert language == "de"


def test_load_model_uses_native_transformers_without_hub_kernels(monkeypatch):
    fake_torch = types.ModuleType("torch")
    fake_torch.cuda = types.SimpleNamespace(is_available=lambda: False)
    fake_torch.bfloat16 = "bf16"
    fake_torch.float32 = "fp32"
    calls = {}

    class FakeNativeProcessor:
        @classmethod
        def from_pretrained(cls, path):
            calls["processor_path"] = path
            return "native-processor"

    class FakeNativeModel:
        @classmethod
        def from_pretrained(cls, path, **kwargs):
            calls["model_path"] = path
            calls["model_kwargs"] = kwargs
            return "native-model"

    fake_transformers = types.ModuleType("transformers")
    fake_transformers.Qwen3ASRProcessor = FakeNativeProcessor
    fake_transformers.Qwen3ASRForConditionalGeneration = FakeNativeModel
    monkeypatch.setitem(sys.modules, "torch", fake_torch)
    monkeypatch.setitem(sys.modules, "transformers", fake_transformers)
    monkeypatch.setattr(serve, "MODEL_PATH", "/tmp/qwen-model")
    monkeypatch.setattr(serve, "model", None)
    monkeypatch.setattr(serve, "processor", None)

    serve.load_model()

    assert serve.processor == "native-processor"
    assert serve.model == "native-model"
    assert calls["processor_path"] == "/tmp/qwen-model"
    assert calls["model_path"] == "/tmp/qwen-model"
    assert calls["model_kwargs"]["use_kernels"] is False


def test_transcribe_resamples_audio_to_16k(monkeypatch):
    fake_torch = types.ModuleType("torch")
    fake_torch.log_softmax = lambda values, dim=-1: FakeArray(
        [0.0 for _ in values.data]
    )
    fake_librosa = types.ModuleType("librosa")
    seen = {}

    def resample(audio, orig_sr, target_sr):
        seen.update(audio=audio, orig_sr=orig_sr, target_sr=target_sr)
        return [0.25, 0.25]

    fake_librosa.resample = resample
    monkeypatch.setitem(sys.modules, "torch", fake_torch)
    monkeypatch.setitem(sys.modules, "librosa", fake_librosa)
    monkeypatch.setattr(serve, "decode_audio", lambda _: ([0.5], 48000))
    fake_processor = FakeProcessor(FakeTokenizer())
    monkeypatch.setattr(serve, "model", FakeModel())
    monkeypatch.setattr(serve, "processor", fake_processor)

    text, _, _ = serve.transcribe("AAAA", "German")

    assert text == "hello"
    assert seen == {"audio": [0.5], "orig_sr": 48000, "target_sr": 16000}
    assert fake_processor.request["audio"] == [0.25, 0.25]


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


class FakeAlignerInputs(dict):
    def to(self, *_args, **_kwargs):
        return self


class FakeAlignerProcessor:
    def __init__(self):
        self.prepare_kwargs = None
        self.decode_kwargs = None

    def prepare_forced_aligner_inputs(self, **kwargs):
        self.prepare_kwargs = kwargs
        return FakeAlignerInputs({"input_ids": FakeArray([[1, 2]])}), [["hola", "mundo"]]

    def decode_forced_alignment(self, **kwargs):
        self.decode_kwargs = kwargs
        return [
            [
                {"text": "hola", "start_time": 0.12, "end_time": 0.34},
                {"text": "mundo", "start_time": 0.34, "end_time": 0.5},
            ]
        ]


class FakeAlignerModel:
    device = "cpu"
    dtype = "float32"

    def __init__(self):
        self.config = types.SimpleNamespace(timestamp_token_id=99)
        self.call_kwargs = None

    def __call__(self, **kwargs):
        self.call_kwargs = kwargs
        return types.SimpleNamespace(logits="logits")


def test_align_words_converts_timestamps_to_milliseconds(monkeypatch):
    fake_torch = types.ModuleType("torch")
    fake_torch.inference_mode = lambda: contextlib.nullcontext()
    monkeypatch.setitem(sys.modules, "torch", fake_torch)
    monkeypatch.setattr(serve, "decode_audio", lambda _: ([0.0] * 16_000, 16_000))
    aligner_model = FakeAlignerModel()
    aligner_processor = FakeAlignerProcessor()
    monkeypatch.setattr(serve, "aligner_model", aligner_model)
    monkeypatch.setattr(serve, "aligner_processor", aligner_processor)

    language, words = serve.align_words("AAAA", "es", "hola mundo")

    assert language == "es"
    assert words == [
        {"text": "hola", "start_ms": 120, "end_ms": 340},
        {"text": "mundo", "start_ms": 340, "end_ms": 500},
    ]
    assert aligner_processor.prepare_kwargs["language"] == "Spanish"
    assert aligner_processor.prepare_kwargs["transcript"] == "hola mundo"
    assert aligner_processor.decode_kwargs["timestamp_token_id"] == 99
    assert aligner_model.call_kwargs["input_ids"].data == [[1, 2]]


def test_align_words_empty_text_skips_model(monkeypatch):
    def fail_decode(_):
        raise AssertionError("decode must not run for empty text")

    monkeypatch.setattr(serve, "decode_audio", fail_decode)
    language, words = serve.align_words("AAAA", "es", "   ")
    assert language == "es"
    assert words == []


def test_align_words_rejects_unsupported_language_and_long_audio(monkeypatch):
    with pytest.raises(ValueError, match="unsupported aligner language"):
        serve.align_words("AAAA", "nl", "hallo")
    monkeypatch.setattr(serve, "decode_audio", lambda _: ([0.0] * (16_000 * 301), 16_000))
    with pytest.raises(ValueError, match="300 seconds"):
        serve.align_words("AAAA", "en", "hello")


def test_align_endpoint_returns_words_and_hides_internal_errors(monkeypatch):
    monkeypatch.setattr(
        serve,
        "align_words",
        lambda audio, language, text: (
            "fr",
            [{"text": "bonjour", "start_ms": 100, "end_ms": 400}],
        ),
    )
    response = client.post(
        "/v1/align",
        json={"audio": "AAAA", "language": "fr", "text": "bonjour"},
    )
    assert response.status_code == 200
    assert response.json() == {
        "language": "fr",
        "words": [{"text": "bonjour", "start_ms": 100, "end_ms": 400}],
    }

    monkeypatch.setattr(
        serve,
        "align_words",
        lambda audio, language, text: (_ for _ in ()).throw(
            ValueError("unsupported aligner language: zz")
        ),
    )
    bad = client.post(
        "/v1/align",
        json={"audio": "AAAA", "language": "zz", "text": "hello"},
    )
    assert bad.status_code == 400

    monkeypatch.setattr(
        serve,
        "align_words",
        lambda audio, language, text: (_ for _ in ()).throw(
            RuntimeError("sensitive transcript text")
        ),
    )
    failed = client.post(
        "/v1/align",
        json={"audio": "AAAA", "language": "en", "text": "secret patient words"},
    )
    assert failed.status_code == 500
    assert "secret" not in failed.json()["detail"]


def test_load_aligner_uses_local_pinned_checkpoint_only(monkeypatch):
    fake_torch = types.ModuleType("torch")
    fake_torch.cuda = types.SimpleNamespace(is_available=lambda: False)
    fake_torch.bfloat16 = "bf16"
    fake_torch.float32 = "fp32"
    calls = {}

    class FakeProcessor:
        @classmethod
        def from_pretrained(cls, path, **kwargs):
            calls["processor"] = (path, kwargs)
            return "aligner-processor"

    class FakeModel:
        @classmethod
        def from_pretrained(cls, path, **kwargs):
            calls["model"] = (path, kwargs)
            return "aligner-model"

    fake_transformers = types.ModuleType("transformers")
    fake_transformers.AutoProcessor = FakeProcessor
    fake_transformers.AutoModelForTokenClassification = FakeModel
    monkeypatch.setitem(sys.modules, "torch", fake_torch)
    monkeypatch.setitem(sys.modules, "transformers", fake_transformers)
    monkeypatch.setattr(serve, "ALIGNER_MODEL_PATH", "/tmp/qwen-aligner")
    monkeypatch.setattr(serve, "aligner_model", None)
    monkeypatch.setattr(serve, "aligner_processor", None)

    serve.load_aligner()

    assert serve.aligner_processor == "aligner-processor"
    assert serve.aligner_model == "aligner-model"
    assert calls["processor"][0] == "/tmp/qwen-aligner"
    assert calls["processor"][1]["local_files_only"] is True
    assert calls["processor"][1]["trust_remote_code"] is False
    assert calls["model"][0] == "/tmp/qwen-aligner"
    assert calls["model"][1]["local_files_only"] is True
    assert calls["model"][1]["trust_remote_code"] is False
    assert calls["model"][1]["use_kernels"] is False
