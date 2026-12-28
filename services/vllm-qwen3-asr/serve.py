"""vllm-qwen3-asr: Qwen3-ASR served through the official qwen-asr runtime."""
import asyncio
import base64
import hmac
import io
import logging
import os
import threading
import time
import wave

import uvicorn
from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import JSONResponse

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger("qwen3-asr")

MODEL_PATH = os.environ.get("MODEL_PATH", "/models/qwen3-asr-1.7b")
# Every language Qwen3-ASR accepts, keyed by ISO code or common alias. The service
# rejects unknown language hints instead of silently falling back to auto-detection.
LANGUAGE_CODES = {
    "ar": "Arabic",
    "cmn": "Chinese",
    "cs": "Czech",
    "da": "Danish",
    "de": "German",
    "el": "Greek",
    "en": "English",
    "es": "Spanish",
    "fa": "Persian",
    "fi": "Finnish",
    "fil": "Filipino",
    "fr": "French",
    "hi": "Hindi",
    "hu": "Hungarian",
    "id": "Indonesian",
    "it": "Italian",
    "ja": "Japanese",
    "ko": "Korean",
    "mk": "Macedonian",
    "ms": "Malay",
    "nl": "Dutch",
    "pl": "Polish",
    "pt": "Portuguese",
    "ro": "Romanian",
    "ru": "Russian",
    "sv": "Swedish",
    "th": "Thai",
    "tl": "Filipino",
    "tr": "Turkish",
    "vi": "Vietnamese",
    "yue": "Cantonese",
    "zh": "Chinese",
}
LANGUAGE_NAMES = {
    name.lower(): name for name in set(LANGUAGE_CODES.values())
}
LANGUAGE_NAMES.update({
    "mandarin": "Chinese",
    "cantonese": "Cantonese",
    "farsi": "Persian",
    "tagalog": "Filipino",
})
LANGUAGE_NAME_TO_CODE = {
    name.lower(): code
    for code, name in LANGUAGE_CODES.items()
    if code not in {"cmn", "tl"}
}

INTERNAL_TOKEN = os.environ.get("SAP_INTERNAL_TOKEN") or None
# Bound free-form context sent to the model; keyterms and prompts are patient data.
MAX_CONTEXT_CHARS = 4096

app = FastAPI(title="vllm-qwen3-asr")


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


model = None
inference_lock = threading.Lock()


@app.on_event("startup")
def load_model():
    global model
    import torch
    from qwen_asr import Qwen3ASRModel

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
    import numpy as np

    samples = np.frombuffer(frames, dtype="<i2").astype(np.float32) / 32768.0
    if channels > 1:
        samples = samples.reshape(-1, channels).mean(axis=1)
    return samples, rate


def language_name(code):
    normalized = code.strip().lower().replace("_", "-")
    if normalized in LANGUAGE_NAMES:
        return LANGUAGE_NAMES[normalized]
    return LANGUAGE_CODES.get(normalized.split("-")[0])


def language_code(name):
    if not isinstance(name, str):
        return None
    normalized = name.strip().lower()
    if not normalized:
        return None
    if normalized in LANGUAGE_CODES:
        return normalized
    return LANGUAGE_NAME_TO_CODE.get(normalized)


def extract_request(payload):
    audio_base64 = None
    language = None
    context_parts = []
    for message in payload.get("messages", []):
        for item in message.get("content", []):
            if item.get("type") == "audio" and item.get("audio"):
                audio_base64 = item["audio"]
            elif item.get("type") == "text" and item.get("text"):
                text = item["text"]
                prefix = "The language is "
                if text.startswith(prefix):
                    code = text[len(prefix) :].strip().rstrip(".")
                    language = language_name(code)
                    if language is None:
                        raise ValueError(f"unsupported language: {code}")
                elif text.strip() == "Transcribe the audio.":
                    continue
                else:
                    # Prompt, keyterm guidance, and untrusted draft hints form
                    # free-form context; patient data is never logged.
                    context_parts.append(text)
    if not audio_base64:
        raise ValueError("no audio content found")
    context = "\n".join(context_parts)[:MAX_CONTEXT_CHARS]
    return audio_base64, language, context


def transcribe(audio_base64, language, context=""):
    import torch
    from qwen_asr import parse_asr_output
    from qwen_asr.inference.qwen3_asr import normalize_audios

    samples, rate = decode_audio(audio_base64)
    wav = normalize_audios((samples, rate))[0]
    prompt = model._build_text_prompt(context=context, force_language=language)
    inputs = model.processor(
        text=[prompt], audio=[wav], return_tensors="pt", padding=True
    )
    inputs = inputs.to(model.model.device).to(model.model.dtype)
    with inference_lock:
        generated = model.model.generate(
            **inputs,
            max_new_tokens=model.max_new_tokens,
            output_scores=True,
        )
    prompt_length = inputs["input_ids"].shape[1]
    token_ids = generated.sequences[:, prompt_length:]
    tokenizer = model.processor.tokenizer
    decoded = tokenizer.batch_decode(
        token_ids,
        skip_special_tokens=True,
        clean_up_tokenization_spaces=False,
    )[0]
    detected_language, text = parse_asr_output(decoded, user_language=language)

    logprobs = []
    for step, logits in enumerate(generated.scores):
        if step >= token_ids.shape[1]:
            break
        token_id = int(token_ids[0, step])
        if tokenizer.eos_token_id is not None and token_id == tokenizer.eos_token_id:
            continue
        log_probability = torch.log_softmax(logits[0].float(), dim=-1)[token_id]
        logprobs.append(
            {
                "token": tokenizer.decode([token_id], skip_special_tokens=False),
                "logprob": float(log_probability.item()),
                "top_logprobs": [],
            }
        )
    return text, language_code(detected_language), logprobs


@app.post("/v1/chat/completions")
async def chat_completions(request: Request):
    if model is None:
        raise HTTPException(status_code=503, detail="Model not loaded")
    try:
        payload = await request.json()
        audio_base64, language, context = extract_request(payload)
        text, detected_language, logprobs = await asyncio.to_thread(
            transcribe, audio_base64, language, context
        )
    except ValueError as error:
        raise HTTPException(status_code=400, detail=str(error)) from error
    except Exception as error:
        # Do not log exception text: prompt/context values are patient data.
        logger.error("transcription failed (%s)", type(error).__name__)
        raise HTTPException(status_code=500, detail=str(error)) from error

    return {
        "id": f"chatcmpl-{int(time.time())}",
        "object": "chat.completion",
        "created": int(time.time()),
        "model": payload.get("model", "qwen3-asr"),
        "language": detected_language,
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": text},
                "logprobs": logprobs,
                "finish_reason": "stop",
            }
        ],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
    }


if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    uvicorn.run(app, host="0.0.0.0", port=port)
