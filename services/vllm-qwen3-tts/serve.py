"""vllm-qwen3-tts: Qwen3-TTS 1.7B served via vLLM-Omni with an OpenAI-compatible
speech endpoint.

CustomVoice (preset speaker) mode ONLY. Voice cloning via `reference_audio`
(the model's Base/cloning path) is intentionally not implemented and is
rejected at the HTTP boundary (`extra="forbid"`) before any model call.
"""
import hmac
import os
import struct
import logging
from collections.abc import Mapping
from typing import AsyncIterator, Optional

import time
import uvicorn
import telemetry
from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import JSONResponse, StreamingResponse
from pydantic import BaseModel, ConfigDict

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger(__name__)

# FlashInfer's sampling kernels JIT-compile with nvcc on first use, which fails
# in runtime-only containers (no CUDA toolchain). PyTorch's sampler works
# without compilation; deployments with a matching toolchain can opt back in.
os.environ.setdefault("VLLM_USE_FLASHINFER_SAMPLER", "0")

INTERNAL_TOKEN = os.environ.get("SAP_INTERNAL_TOKEN") or None

telemetry.configure("vllm-qwen3-tts", "model")
app = FastAPI(title="vllm-qwen3-tts")
telemetry.instrument_app(app, "qwen3-tts")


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

# Lazy-loaded vLLM-Omni TTS engine
engine = None
model_loaded = False

DEFAULT_MODEL_PATH = "/models/qwen3-tts-1.7b"
DEFAULT_VOICE = "vivian"

# Gateway language codes -> Qwen3-TTS language names (codec_language_id keys).
_LANGUAGE_BY_CODE = {
    "en": "English",
    "zh": "Chinese",
    "ja": "Japanese",
    "ko": "Korean",
    "de": "German",
    "fr": "French",
    "ru": "Russian",
    "pt": "Portuguese",
    "es": "Spanish",
    "it": "Italian",
}

_prompt_cache = {}


class SpeechRequest(BaseModel):
    # `extra="forbid"` is the voice-cloning guard: `reference_audio` (and any
    # other unknown field) is rejected with HTTP 422 before any model call.
    # This service is CustomVoice-only; the Base/cloning path is not exposed.
    model_config = ConfigDict(extra="forbid")

    model: str = "qwen3-tts"
    input: str
    voice: str
    language: Optional[str] = None
    response_format: str = "wav"    # "wav" | "opus"
    stream: bool = False            # ignored: this service always streams (chunked)


def _normalize_language(language: Optional[str]) -> str:
    """Map gateway ISO codes (en, zh, pt-br, ...) to Qwen3-TTS language names."""
    if not language:
        return "Auto"
    raw = language.strip()
    lowered = raw.lower()
    if lowered in _LANGUAGE_BY_CODE:
        return _LANGUAGE_BY_CODE[lowered]
    base = lowered.split("-", maxsplit=1)[0]
    if base in _LANGUAGE_BY_CODE:
        return _LANGUAGE_BY_CODE[base]
    for name in set(_LANGUAGE_BY_CODE.values()):
        if lowered == name.lower():
            return name
    return "Auto"


def _normalize_voice(voice: str) -> str:
    """Map the gateway's generic "default" voice to a Qwen3-TTS preset speaker."""
    if voice.strip().lower() == "default":
        return os.environ.get("DEFAULT_VOICE", DEFAULT_VOICE)
    return voice


def _prompt_resources(model_path: str):
    """Load and cache tokenizer + talker config for prompt-length estimation."""
    cached = _prompt_cache.get(model_path)
    if cached is not None:
        return cached
    from transformers import AutoTokenizer
    from vllm_omni.model_executor.models.qwen3_tts.configuration_qwen3_tts import (
        Qwen3TTSConfig,
    )

    tokenizer = AutoTokenizer.from_pretrained(
        model_path, trust_remote_code=True, padding_side="left"
    )
    config = Qwen3TTSConfig.from_pretrained(model_path, trust_remote_code=True)
    talker_config = getattr(config, "talker_config", None)
    cached = (
        tokenizer,
        getattr(talker_config, "codec_language_id", None),
        getattr(talker_config, "spk_is_dialect", None),
    )
    _prompt_cache[model_path] = cached
    return cached


def _estimate_prompt_len(model_path: str, tts_params: dict) -> int:
    """Mirror vLLM-Omni's Qwen3-TTS prompt-length estimator for offline prompts."""
    try:
        from vllm_omni.model_executor.models.qwen3_tts.prompt_embeds_builder import (
            Qwen3TTSPromptEmbedsBuilder,
        )

        tokenizer, codec_language_id, spk_is_dialect = _prompt_resources(model_path)
        return Qwen3TTSPromptEmbedsBuilder.estimate_prompt_len_from_additional_information(
            additional_information=tts_params,
            task_type="CustomVoice",
            tokenize_prompt=lambda text: tokenizer(text, padding=False)["input_ids"],
            codec_language_id=codec_language_id,
            spk_is_dialect=spk_is_dialect,
        )
    except Exception as e:
        logger.warning("Failed to estimate Qwen3-TTS prompt length; using 2048: %s", e)
        return 2048


def _build_tts_prompt(model_path: str, text: str, voice: str, language: Optional[str]) -> dict:
    """Build the Omni prompt for Qwen3-TTS CustomVoice (preset speaker) synthesis."""
    tts_params = {
        "task_type": ["CustomVoice"],
        "text": [text],
        "language": [_normalize_language(language)],
        "speaker": [_normalize_voice(voice)],
        "instruct": [""],
        "max_new_tokens": [2048],
    }
    return {
        "prompt_token_ids": [0] * _estimate_prompt_len(model_path, tts_params),
        "additional_information": tts_params,
    }


def load_model():
    """Load the vLLM-Omni TTS engine from MODEL_PATH. Called lazily."""
    global engine, model_loaded
    started = time.perf_counter()
    model_path = os.environ.get("MODEL_PATH", DEFAULT_MODEL_PATH)
    logger.info(f"Loading vLLM-Omni TTS engine from {model_path}...")
    try:
        from vllm_omni import AsyncOmni
    except ImportError as e:
        # Fail here, loudly — never silently fake audio in production.
        telemetry.record_load("qwen3-tts", started, "load_error")
        logger.error(f"vLLM-Omni is not installed: {e}")
        raise
    try:
        engine = AsyncOmni(
            model=model_path,
            trust_remote_code=True,
            enforce_eager=True,  # Disable CUDA graphs for audio models
        )
        model_loaded = True
        telemetry.record_load("qwen3-tts", started)
        logger.info("TTS model loaded successfully")
    except Exception as e:
        telemetry.record_load("qwen3-tts", started, "load_error")
        logger.error(f"Failed to load TTS model: {e}")
        raise


def _ensure_loaded() -> None:
    """Lazily load the engine; raise HTTP 503 if it cannot load."""
    global model_loaded
    if model_loaded:
        return
    try:
        load_model()
    except Exception as e:
        logger.error(f"TTS model failed to load: {e}")
    if not model_loaded:
        raise HTTPException(status_code=503, detail="Model not loaded")


def wav_header(sample_rate: int = 24000, channels: int = 1, bits: int = 16) -> bytes:
    """Build a valid 44-byte RIFF/WAVE header for streamed PCM.

    Data chunk size is 0: the length is unknown while streaming.
    """
    byte_rate = sample_rate * channels * bits // 8
    block_align = channels * bits // 8
    return struct.pack(
        "<4sI4s4sIHHIIHH4sI",
        b"RIFF", 36,              # RIFF chunk size (header-only)
        b"WAVE", b"fmt ", 16,     # fmt sub-chunk
        1,                        # PCM format
        channels, sample_rate,
        byte_rate, block_align, bits,
        b"data", 0,               # data size unknown while streaming
    )


def _to_pcm_bytes(audio) -> bytes:
    """Convert a float waveform or tensor/list into 16-bit mono PCM bytes."""
    import numpy as np

    if hasattr(audio, "detach"):
        audio = audio.detach().cpu().numpy()
    elif hasattr(audio, "cpu"):
        audio = audio.cpu().numpy()
    samples = np.asarray(audio, dtype=np.float32).reshape(-1)
    if samples.size == 0:
        return b""
    return (np.clip(samples, -1.0, 1.0) * 32767).astype(np.int16).tobytes()


def _coerce_sample_rate(value) -> Optional[int]:
    if value is None:
        return None
    if isinstance(value, (list, tuple)):
        for candidate in reversed(value):
            rate = _coerce_sample_rate(candidate)
            if rate is not None:
                return rate
        return None
    numel = getattr(value, "numel", None)
    if callable(numel) and numel() == 0:
        return None
    size = getattr(value, "size", None)
    if isinstance(size, int) and size == 0:
        return None
    if hasattr(value, "item"):
        value = value.item()
    try:
        return int(value)
    except (TypeError, ValueError):
        return None


def _extract_audio_output(output) -> tuple[Optional[Mapping], Optional[str]]:
    """Return (multimodal_output dict, audio key) from an OmniRequestOutput."""
    mm = getattr(output, "multimodal_output", None)
    if not mm:
        for completion in getattr(output, "outputs", None) or []:
            completion_mm = getattr(completion, "multimodal_output", None)
            if completion_mm:
                mm = completion_mm
                break
    if not mm:
        return None, None
    for key in ("audio", "model_outputs"):
        if key in mm:
            return mm, key
    return None, None


async def _generate_with_engine(engine, text: str, voice: str, language: Optional[str],
                                sample_rate: int = 24000) -> AsyncIterator[bytes]:
    """vLLM-Omni AsyncOmni TTS call — the ONLY place the engine is invoked.

    This is the single seam between the service and the vLLM-Omni engine;
    tests monkeypatch `synthesize`, never this function. Yields 16-bit mono
    PCM chunks (~50 ms each) as the async engine produces them.
    """
    model_path = os.environ.get("MODEL_PATH", DEFAULT_MODEL_PATH)
    prompt = _build_tts_prompt(model_path, text, voice, language)
    async for output in engine.generate(prompt):
        mm, key = _extract_audio_output(output)
        if key is None:
            continue
        rate = _coerce_sample_rate(mm.get("sr")) or sample_rate
        chunk_bytes = max(2, (rate // 20) * 2)
        audio = mm[key]
        chunks = audio if isinstance(audio, (list, tuple)) else [audio]
        for chunk in chunks:
            pcm = _to_pcm_bytes(chunk)
            for i in range(0, len(pcm), chunk_bytes):
                yield pcm[i:i + chunk_bytes]


async def synthesize(text: str, voice: str, language: Optional[str], response_format: str) -> AsyncIterator[bytes]:
    """Stream audio for `text`: WAV header first, then PCM chunks.

    Lazily loads the model on first call; raises HTTPException(503) if the
    engine cannot be loaded. Only WAV output is produced here — the endpoint
    rejects `response_format=opus` before streaming starts.
    """
    global engine
    _ensure_loaded()
    if response_format != "wav":
        raise HTTPException(
            status_code=400,
            detail=f"Unsupported response_format: {response_format}",
        )
    sample_rate = 24000
    yield wav_header(sample_rate=sample_rate)
    async for chunk in _generate_with_engine(engine, text, voice, language, sample_rate=sample_rate):
        yield chunk


@app.get("/health")
async def health():
    return {"status": "ok", "model_loaded": model_loaded}


@app.post("/v1/audio/speech")
async def speech(request: SpeechRequest, http_request: Request):
    """OpenAI-compatible speech synthesis. Always returns streamed audio."""
    started = time.perf_counter()

    def failed(status: int, detail: str, error_type: str):
        return JSONResponse(
            status_code=status,
            content={
                "detail": detail,
                "error": error_type,
                "usage": telemetry.estimate_usage_report(
                    "synthesize", "qwen3-tts", started, error_type=error_type
                ),
            },
        )

    if not request.input.strip():
        return failed(400, "input must not be empty", "invalid_request")
    if request.response_format == "opus":
        return failed(
            400,
            "response_format=opus is not supported by vllm-qwen3-tts; route to torch-chatterbox",
            "invalid_request",
        )
    try:
        _ensure_loaded()
    except HTTPException as error:
        return failed(error.status_code, str(error.detail), "model_not_loaded")
    media_type = "audio/wav" if request.response_format == "wav" else "audio/ogg"
    tracker = telemetry.service_tracker("synthesize:qwen3-tts", True, "characters")
    if (http_request.headers.get("x-sap-usage-stream") or "").strip() in ("1", "true", "events"):
        return StreamingResponse(
            telemetry.wrap_usage_audio_stream(
                synthesize(request.input, request.voice, request.language, request.response_format),
                "synthesize",
                "qwen3-tts",
                24000,
                tracker,
                weight=max(1.0, float(len(request.input))),
            ),
            media_type="application/x-ndjson",
        )
    return StreamingResponse(
        telemetry.wrap_audio_stream(
            synthesize(request.input, request.voice, request.language, request.response_format),
            "synthesize",
            "qwen3-tts",
            24000,
        ),
        media_type=media_type,
    )


if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    uvicorn.run(app, host="0.0.0.0", port=port)
