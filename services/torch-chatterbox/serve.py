"""torch-chatterbox: Chatterbox-Multilingual V3 streaming TTS service.

Serves the exact same text-in -> streamed-audio-out HTTP interface as
vllm-qwen3-tts (Phase 20 Task 1) so the gateway's tier routing is a single
branch, not two code paths.

Preset-voice mode ONLY: no voice cloning, no ``reference_audio``, no "Base"
mode. Chatterbox-Multilingual V3 natively supports cloning a voice from a
reference sample; that capability is deliberately never exposed at the API
boundary (tts-streaming-prd.md §2). Voices are preset agent voices only.

Finetune preference: Chatterbox-Multilingual V3 ships a general multilingual
checkpoint plus dedicated single-language finetunes (zh-cmn, es-mx-latam,
pt-br, es-es, pt-pt, hi). When the request language matches a finetune, the
finetune is preferred over the general checkpoint (PRD §4.2).
"""
import array
import hmac
import logging
import os
import struct
import sys
import threading
from typing import Any, Iterator, Optional

import time
import uvicorn
import telemetry
from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import JSONResponse, StreamingResponse
from pydantic import BaseModel, ConfigDict

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger(__name__)

INTERNAL_TOKEN = os.environ.get("SAP_INTERNAL_TOKEN") or None

telemetry.configure("torch-chatterbox", "model")
app = FastAPI(title="torch-chatterbox")
telemetry.instrument_app(app, "chatterbox")


@app.middleware("http")
async def require_internal_token(request: Request, call_next):
    if INTERNAL_TOKEN and request.url.path != "/health":
        auth = request.headers.get("authorization", "")
        token = auth[len("Bearer "):] if auth.startswith("Bearer ") else ""
        if not hmac.compare_digest(token.encode(), INTERNAL_TOKEN.encode()):
            return JSONResponse(
                status_code=401,
                content={"detail": "Unauthorized"},
                headers={"WWW-Authenticate": "Bearer"},
            )
    return await call_next(request)

# Lazy-loaded Chatterbox engine. `chatterbox` is never imported at module
# import time so the service (and its tests) can run without it installed.
engine = None
engine_path: Optional[str] = None
model_loaded = False
_engine_lock = threading.RLock()

DEFAULT_MODEL_PATH = "/models/chatterbox-multilingual-v3"
DEFAULT_FINETUNE_PATH = "/models/chatterbox-finetunes"

# Supported languages per PRD §4.2 (ISO 639-1 codes):
# Arabic, Danish, German, Greek, English, Spanish, Finnish, French, Hebrew,
# Hindi, Italian, Japanese, Korean, Malay, Dutch, Norwegian, Polish,
# Portuguese, Russian, Swedish, Swahili, Turkish, Chinese.
# Exposed for documentation; routing lives in the gateway, not here.
SUPPORTED_LANGUAGES: frozenset[str] = frozenset({
    "ar", "da", "de", "el", "en", "es", "fi", "fr", "he", "hi", "it", "ja",
    "ko", "ms", "nl", "no", "pl", "pt", "ru", "sv", "sw", "tr", "zh",
})

# Dedicated single-language finetunes (PRD §4.2). Keys are the canonical
# language codes; values are the subdirectory names under FINETUNE_PATH.
FINETUNE_CHECKPOINTS: dict[str, str] = {
    "zh-cmn": "zh-cmn",
    "es-mx-latam": "es-mx-latam",
    "pt-br": "pt-br",
    "es-es": "es-es",
    "pt-pt": "pt-pt",
    "hi": "hi",
}

# Normalization aliases: incoming language variants that map onto a finetune
# key. Region subtags are stripped for everything else.
_LANGUAGE_ALIASES: dict[str, str] = {
    "zh": "zh-cmn",
    "zh-cn": "zh-cmn",
    "zh-cmn": "zh-cmn",
    "cmn": "zh-cmn",
    "es-mx": "es-mx-latam",
    "es-419": "es-mx-latam",
    "es-mx-latam": "es-mx-latam",
    "pt-br": "pt-br",
    "es-es": "es-es",
    "pt-pt": "pt-pt",
    "hi": "hi",
}

WAV_SAMPLE_RATE = 24000
WAV_BITS_PER_SAMPLE = 16
WAV_NUM_CHANNELS = 1


class SpeechRequest(BaseModel):
    """Speech synthesis request. Preset-voice mode only.

    ``extra="forbid"`` rejects unknown fields — including ``reference_audio``
    — at the API boundary with a 422, so a cloning request never reaches the
    model.
    """

    model: str = "chatterbox"
    input: str
    voice: str
    language: Optional[str] = None
    response_format: str = "wav"
    stream: bool = False

    model_config = ConfigDict(extra="forbid")


def wav_header(
    sample_rate: int = WAV_SAMPLE_RATE,
    num_channels: int = WAV_NUM_CHANNELS,
    bits_per_sample: int = WAV_BITS_PER_SAMPLE,
    data_size: int = 0,
) -> bytes:
    """Return a canonical 44-byte RIFF/WAVE PCM header."""
    byte_rate = sample_rate * num_channels * bits_per_sample // 8
    block_align = num_channels * bits_per_sample // 8
    return struct.pack(
        "<4sI4s4sIHHIIHH4sI",
        b"RIFF", 36 + data_size, b"WAVE", b"fmt ", 16,
        1, num_channels, sample_rate, byte_rate, block_align, bits_per_sample,
        b"data", data_size,
    )


def _normalize_language(language: Optional[str]) -> Optional[str]:
    """Normalize an incoming language code to a finetune key or base code.

    Lowercases, then maps known variants onto their finetune keys (keeping the
    exact keys es-mx-latam/zh-cmn/pt-br/es-es/pt-pt intact), then strips the
    region subtag from anything else. Returns None for unrecognized input.
    """
    if not language:
        return None
    lang = language.strip().lower()
    if lang in _LANGUAGE_ALIASES:
        return _LANGUAGE_ALIASES[lang]
    base = lang.split("-", maxsplit=1)[0]
    return base if base in SUPPORTED_LANGUAGES else None


def checkpoint_for(language: Optional[str]) -> str:
    """Prefer a matching single-language finetune, else the general multilingual checkpoint."""
    key = _normalize_language(language)
    if key in FINETUNE_CHECKPOINTS:
        return os.path.join(
            os.environ.get("FINETUNE_PATH", DEFAULT_FINETUNE_PATH),
            FINETUNE_CHECKPOINTS[key],
        )
    return os.environ.get("MODEL_PATH", DEFAULT_MODEL_PATH)


def resolve_checkpoint(language: Optional[str]) -> str:
    """Select the preferred checkpoint when it is staged, else the general model.

    ``checkpoint_for`` describes the preference mapping; a finetune only wins
    when its directory is present on disk (the general checkpoint is baked at
    MODEL_PATH even when no single-language finetunes are staged).
    """
    preferred = checkpoint_for(language)
    general = os.environ.get("MODEL_PATH", DEFAULT_MODEL_PATH)
    if preferred != general and os.path.isdir(preferred):
        return preferred
    return general


def _engine_language_id(language: Optional[str]) -> Optional[str]:
    """Map an incoming language or finetune key to Chatterbox's language_id.

    The package accepts only base language codes (``ar``, ``es``, ``zh``, ...),
    not finetune keys such as ``es-mx-latam`` or ``zh-cmn``.
    """
    key = _normalize_language(language)
    if key is None:
        return None
    if key in FINETUNE_CHECKPOINTS:
        return key.split("-", maxsplit=1)[0]
    return key


def _engine_sample_rate(engine: Any) -> int:
    """Return the engine's output sample rate (Chatterbox exposes ``sr``)."""
    return int(getattr(engine, "sr", getattr(engine, "sample_rate", WAV_SAMPLE_RATE)))


def _waveform_to_pcm(waveform: Any) -> bytes:
    """Convert a model waveform (tensor/array/sequence in [-1, 1]) to 16-bit PCM."""
    if hasattr(waveform, "detach"):
        waveform = waveform.detach().cpu()
    if hasattr(waveform, "tolist"):
        waveform = waveform.tolist()

    samples: list[int] = []

    def _append(value: Any) -> None:
        if isinstance(value, (list, tuple)):
            for item in value:
                _append(item)
            return
        clipped = max(-1.0, min(1.0, float(value)))
        samples.append(int(clipped * 32767))

    _append(waveform)
    pcm = array.array("h", samples)
    if sys.byteorder == "big":
        pcm.byteswap()
    return pcm.tobytes()


def _generate_with_engine(engine: Any, text: str, language: Optional[str]) -> Iterator[bytes]:
    """Generate audio with Chatterbox's local API and yield PCM chunks."""
    waveform = engine.generate(text, language_id=_engine_language_id(language))
    pcm = _waveform_to_pcm(waveform)
    chunk_bytes = max(1, _engine_sample_rate(engine) // 20) * 2
    for i in range(0, len(pcm), chunk_bytes):
        yield pcm[i:i + chunk_bytes]


def _patch_offline_cangjie() -> None:
    """Load ``Cangjie5_TC.json`` from the checkpoint instead of the Hub.

    chatterbox-tts 0.1.7 calls ``hf_hub_download(cache_dir=ckpt_dir)``, which
    expects the Hugging Face cache layout rather than the flat file staged
    under MODEL_PATH and fails under ``HF_HUB_OFFLINE=1``. Redirect that
    filename to the staged file (falling back to MODEL_PATH for finetunes) so
    Chinese tokenization never touches the network.
    """
    from chatterbox.models.tokenizers import tokenizer as tokenizer_module

    original = getattr(
        tokenizer_module, "_sap_original_hf_hub_download",
        tokenizer_module.hf_hub_download,
    )

    def local_hf_hub_download(*args, **kwargs):
        if kwargs.get("filename") == "Cangjie5_TC.json":
            candidates = []
            cache_dir = kwargs.get("cache_dir")
            if cache_dir:
                candidates.append(os.path.join(str(cache_dir), "Cangjie5_TC.json"))
            candidates.append(
                os.path.join(os.environ.get("MODEL_PATH", DEFAULT_MODEL_PATH),
                             "Cangjie5_TC.json")
            )
            for candidate in candidates:
                if os.path.isfile(candidate):
                    return candidate
            raise FileNotFoundError(
                "Cangjie5_TC.json not staged under checkpoint or MODEL_PATH"
            )
        return original(*args, **kwargs)

    tokenizer_module.hf_hub_download = local_hf_hub_download
    tokenizer_module._sap_original_hf_hub_download = original


def _release_engine(old_engine: Any) -> None:
    """Drop the previous engine reference and release CUDA cache."""
    del old_engine
    try:
        import torch
    except ImportError:
        return
    if torch.cuda.is_available():
        torch.cuda.empty_cache()


def load_model(language: Optional[str] = None):
    """Load the selected local Chatterbox checkpoint via ``from_local``.

    Weights are loaded from disk only (never downloaded at runtime). The
    import happens inside this function so the module stays importable
    without chatterbox installed.
    """
    global engine, engine_path, model_loaded
    with _engine_lock:
        model_path = resolve_checkpoint(language)
        if model_loaded and engine is not None and engine_path == model_path:
            return
        started = time.perf_counter()
        logger.info(f"Loading Chatterbox model from {model_path}...")
        try:
            from chatterbox.mtl_tts import ChatterboxMultilingualTTS
            _patch_offline_cangjie()
        except Exception as e:
            telemetry.record_load("chatterbox", started, "load_error")
            logger.error(f"Failed to load model: {e}")
            raise
        old_engine = engine
        engine = None
        engine_path = None
        model_loaded = False
        if old_engine is not None:
            _release_engine(old_engine)
        try:
            loaded = ChatterboxMultilingualTTS.from_local(model_path, "cuda")
            tokenizer = getattr(loaded, "tokenizer", None)
            converter = getattr(tokenizer, "cangjie_converter", None)
            if converter is not None and not getattr(converter, "word2cj", None):
                raise RuntimeError(
                    "Chinese Cangjie mapping failed to load; "
                    "stage Cangjie5_TC.json with the model weights"
                )
        except Exception as e:
            telemetry.record_load("chatterbox", started, "load_error")
            logger.error(f"Failed to load model: {e}")
            raise
        engine = loaded
        engine_path = model_path
        model_loaded = True
        telemetry.record_load("chatterbox", started)
        logger.info("Model loaded successfully")


def synthesize(text: str, voice: str, language: Optional[str],
               response_format: str) -> Iterator[bytes]:
    """Stream synthesis: yield a 44-byte RIFF/WAVE header, then PCM chunks.

    Chatterbox's local API generates a waveform tensor in one call; the
    service slices it into ~50 ms PCM chunks as it yields the response.
    ``voice`` is accepted for interface parity (preset voices use the
    checkpoint's bundled conditionals; cloning is never exposed).
    ``response_format`` is accepted for interface parity with vllm-qwen3-tts;
    the wire format is always PCM (WAV container).
    """
    target = resolve_checkpoint(language)
    with _engine_lock:
        if engine is None or engine_path != target:
            load_model(language)
        loaded_engine = engine if engine_path == target else None
    if loaded_engine is None:
        raise RuntimeError("engine not loaded; call load_model() first")
    sample_rate = _engine_sample_rate(loaded_engine)
    yield wav_header(sample_rate=sample_rate)
    yield from _generate_with_engine(loaded_engine, text, language)


@app.get("/health")
async def health():
    return {"status": "ok", "model_loaded": model_loaded}


@app.post("/v1/audio/speech")
async def audio_speech(request: SpeechRequest, http_request: Request):
    started = time.perf_counter()

    def failed(status: int, detail: str, error_type: str):
        return JSONResponse(
            status_code=status,
            content={
                "detail": detail,
                "error": error_type,
                "usage": telemetry.estimate_usage_report(
                    "synthesize", "chatterbox", started, error_type=error_type
                ),
            },
        )

    if not request.input.strip():
        return failed(400, "Input text is empty", "invalid_request")

    target = resolve_checkpoint(request.language)
    with _engine_lock:
        needs_load = (
            not model_loaded or engine is None or engine_path != target
        )
    if needs_load:
        try:
            load_model(request.language)
        except Exception as e:
            logger.error(f"Failed to load model: {e}")

    with _engine_lock:
        ready = model_loaded and engine is not None and engine_path == target
    if not ready:
        return failed(503, "Model not loaded", "model_not_loaded")

    if request.response_format not in ("wav", "ogg"):
        return failed(400, "response_format must be 'wav' or 'ogg'", "invalid_request")

    media_type = "audio/wav" if request.response_format == "wav" else "audio/ogg"
    tracker = telemetry.service_tracker("synthesize:chatterbox", True, "characters")
    if (http_request.headers.get("x-sap-usage-stream") or "").strip() in ("1", "true", "events"):
        return StreamingResponse(
            telemetry.wrap_usage_audio_stream(
                synthesize(request.input, request.voice, request.language,
                           request.response_format),
                "synthesize",
                "chatterbox",
                24000,
                tracker,
                weight=max(1.0, float(len(request.input))),
            ),
            media_type="application/x-ndjson",
        )
    return StreamingResponse(
        telemetry.wrap_audio_stream(
            synthesize(request.input, request.voice, request.language,
                       request.response_format),
            "synthesize",
            "chatterbox",
            24000,
        ),
        media_type=media_type,
    )


if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    uvicorn.run(app, host="0.0.0.0", port=port)
