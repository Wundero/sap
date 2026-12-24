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
from typing import Iterator, Optional

import uvicorn
from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import JSONResponse, StreamingResponse
from pydantic import BaseModel, ConfigDict

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger(__name__)

INTERNAL_TOKEN = os.environ.get("SAP_INTERNAL_TOKEN") or None

app = FastAPI(title="vllm-qwen3-tts")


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


def load_model():
    """Load the vLLM-Omni TTS engine from MODEL_PATH. Called lazily."""
    global engine, model_loaded
    model_path = os.environ.get("MODEL_PATH", "/models/qwen3-tts-1.7b")
    logger.info(f"Loading vLLM-Omni TTS engine from {model_path}...")
    try:
        from vllm_omni import LLM as OmniLLM
    except ImportError as e:
        # Fail here, loudly — never silently fake audio in production.
        logger.error(f"vLLM-Omni is not installed: {e}")
        raise
    try:
        engine = OmniLLM(
            model=model_path,
            trust_remote_code=True,
            enforce_eager=True,  # Disable CUDA graphs for audio models
        )
        model_loaded = True
        logger.info("TTS model loaded successfully")
    except Exception as e:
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


def _generate_with_engine(engine, text: str, voice: str, language: Optional[str],
                          sample_rate: int = 24000) -> Iterator[bytes]:
    """vLLM-Omni TTS call — the ONLY place the engine is invoked.

    This is the single seam between the service and the vLLM-Omni engine;
    tests monkeypatch `synthesize`, never this function. Yields 16-bit mono
    PCM chunks (~50 ms each) so audio streams incrementally.
    """
    import numpy as np

    conversation = [{"role": "user", "content": [{"type": "text", "text": text}]}]
    outputs = engine.generate(
        conversation,
        use_audio=True,
        voice=voice,
        language=language,
        sampling_params={"temperature": 0.0},
    )
    audio = outputs[0].audio  # float32 numpy array in [-1, 1]
    pcm = (np.clip(audio, -1.0, 1.0) * 32767).astype(np.int16)
    chunk_size = sample_rate // 20
    for i in range(0, len(pcm), chunk_size):
        yield pcm[i:i + chunk_size].tobytes()


def synthesize(text: str, voice: str, language: Optional[str], response_format: str) -> Iterator[bytes]:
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
    yield from _generate_with_engine(engine, text, voice, language, sample_rate=sample_rate)


@app.get("/health")
async def health():
    return {"status": "ok", "model_loaded": model_loaded}


@app.post("/v1/audio/speech")
async def speech(request: SpeechRequest):
    """OpenAI-compatible speech synthesis. Always returns streamed audio."""
    if not request.input.strip():
        raise HTTPException(status_code=400, detail="input must not be empty")
    if request.response_format == "opus":
        raise HTTPException(
            status_code=400,
            detail="response_format=opus is not supported by vllm-qwen3-tts; route to torch-chatterbox",
        )
    _ensure_loaded()
    media_type = "audio/wav" if request.response_format == "wav" else "audio/ogg"
    return StreamingResponse(
        synthesize(request.input, request.voice, request.language, request.response_format),
        media_type=media_type,
    )


if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    uvicorn.run(app, host="0.0.0.0", port=port)
