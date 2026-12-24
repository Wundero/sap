"""vllm-qwen3-asr: Qwen3-ASR served through the official qwen-asr runtime."""
import asyncio
import base64
import io
import logging
import os
import threading
import time
import wave

import numpy as np
import torch
import uvicorn
from fastapi import FastAPI, HTTPException, Request
from qwen_asr import Qwen3ASRModel

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger("qwen3-asr")

MODEL_PATH = os.environ.get("MODEL_PATH", "/models/qwen3-asr-1.7b")
LANGUAGE_NAMES = {"en": "English", "fr": "French", "es": "Spanish"}

app = FastAPI(title="vllm-qwen3-asr")
model = None
inference_lock = threading.Lock()


@app.on_event("startup")
def load_model():
    global model
    device = "cuda:0" if torch.cuda.is_available() else "cpu"
    dtype = torch.bfloat16 if device.startswith("cuda") else torch.float32
    logger.info("loading %s on %s", MODEL_PATH, device)
    model = Qwen3ASRModel.from_pretrained(
        MODEL_PATH,
        dtype=dtype,
        device_map=device,
        max_inference_batch_size=1,
        max_new_tokens=1024,
    )
    logger.info("model loaded")


@app.get("/health")
async def health():
    if model is None:
        raise HTTPException(status_code=503, detail="Model not loaded")
    return {"status": "ok"}


def decode_audio(audio_base64):
    try:
        raw = base64.b64decode(audio_base64)
        with wave.open(io.BytesIO(raw), "rb") as wav:
            channels = wav.getnchannels()
            rate = wav.getframerate()
            width = wav.getsampwidth()
            frames = wav.readframes(wav.getnframes())
    except Exception as error:
        raise ValueError(f"invalid WAV audio: {error}") from error
    if width != 2:
        raise ValueError("only 16-bit PCM WAV is supported")
    samples = np.frombuffer(frames, dtype="<i2").astype(np.float32) / 32768.0
    if channels > 1:
        samples = samples.reshape(-1, channels).mean(axis=1)
    return samples, rate


def extract_request(payload):
    audio_base64 = None
    language = None
    for message in payload.get("messages", []):
        for item in message.get("content", []):
            if item.get("type") == "audio" and item.get("audio"):
                audio_base64 = item["audio"]
            elif item.get("type") == "text" and item.get("text"):
                text = item["text"]
                prefix = "The language is "
                if text.startswith(prefix):
                    code = text[len(prefix) :].strip().rstrip(".").lower()
                    language = LANGUAGE_NAMES.get(code)
                elif audio_base64 is None:
                    language = None
    if not audio_base64:
        raise ValueError("no audio content found")
    return audio_base64, language


def transcribe(audio_base64, language):
    samples, rate = decode_audio(audio_base64)
    with inference_lock:
        results = model.transcribe(audio=(samples, rate), language=language)
    if not results:
        return ""
    return results[0].text


@app.post("/v1/chat/completions")
async def chat_completions(request: Request):
    if model is None:
        raise HTTPException(status_code=503, detail="Model not loaded")
    try:
        payload = await request.json()
        audio_base64, language = extract_request(payload)
        text = await asyncio.to_thread(transcribe, audio_base64, language)
    except ValueError as error:
        raise HTTPException(status_code=400, detail=str(error)) from error
    except Exception as error:
        logger.exception("transcription failed")
        raise HTTPException(status_code=500, detail=str(error)) from error

    return {
        "id": f"chatcmpl-{int(time.time())}",
        "object": "chat.completion",
        "created": int(time.time()),
        "model": payload.get("model", "qwen3-asr"),
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": text},
                "logprobs": [],
                "finish_reason": "stop",
            }
        ],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
    }


if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    uvicorn.run(app, host="0.0.0.0", port=port)
