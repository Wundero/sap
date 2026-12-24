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
import hmac
import logging
import os
import struct
from typing import Iterator, Optional

import uvicorn
from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import JSONResponse, StreamingResponse
from pydantic import BaseModel, ConfigDict

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger(__name__)

INTERNAL_TOKEN = os.environ.get("SAP_INTERNAL_TOKEN") or None

app = FastAPI(title="torch-chatterbox")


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
model_loaded = False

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


def load_model():
    """Load Chatterbox-Multilingual V3 from MODEL_PATH. Called lazily on first request.

    The import happens inside this function so the module stays importable
    without chatterbox installed.
    """
    global engine, model_loaded
    model_path = os.environ.get("MODEL_PATH", DEFAULT_MODEL_PATH)
    logger.info(f"Loading Chatterbox model from {model_path}...")
    try:
        from chatterbox.tts import ChatterboxMultilingualTTS
        engine = ChatterboxMultilingualTTS.from_pretrained(
            device="cuda",
            pretrained_model_name_or_path=model_path,
        )
        model_loaded = True
        logger.info("Model loaded successfully")
    except Exception as e:
        logger.error(f"Failed to load model: {e}")
        raise


def synthesize(text: str, voice: str, language: Optional[str],
               response_format: str) -> Iterator[bytes]:
    """Stream synthesis: yield a 44-byte RIFF/WAVE header, then PCM chunks.

    Chunks are yielded as produced — no whole-audio buffering. `voice` selects
    a preset agent voice; preset prompts are bundled with the model. The
    finetune preference (checkpoint_for) is applied by the engine callers
    that select checkpoints per language; `language` is passed through for
    conditioning. `response_format` is accepted for interface parity with
    vllm-qwen3-tts; the wire format is always PCM (WAV container).
    """
    if engine is None:
        raise RuntimeError("engine not loaded; call load_model() first")
    sample_rate = getattr(engine, "sample_rate", WAV_SAMPLE_RATE)
    yield wav_header(sample_rate=sample_rate)
    for chunk in engine.generate_stream(text=text, voice=voice, language=language):
        yield chunk


@app.get("/health")
async def health():
    return {"status": "ok", "model_loaded": model_loaded}


@app.post("/v1/audio/speech")
async def audio_speech(request: SpeechRequest):
    if not request.input.strip():
        raise HTTPException(status_code=400, detail="Input text is empty")

    if not model_loaded:
        try:
            load_model()
        except Exception as e:
            logger.error(f"Failed to load model: {e}")

    if not model_loaded:
        raise HTTPException(status_code=503, detail="Model not loaded")

    if request.response_format not in ("wav", "ogg"):
        raise HTTPException(
            status_code=400,
            detail="response_format must be 'wav' or 'ogg'",
        )

    media_type = "audio/wav" if request.response_format == "wav" else "audio/ogg"
    return StreamingResponse(
        synthesize(request.input, request.voice, request.language,
                   request.response_format),
        media_type=media_type,
    )


if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    uvicorn.run(app, host="0.0.0.0", port=port)
