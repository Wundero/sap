"""vllm-qwen3-asr: Qwen3-ASR served through native Transformers."""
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
ALIGNER_MODEL_PATH = os.environ.get(
    "ALIGNER_MODEL_PATH", "/models/qwen3-forced-aligner-0.6b"
)
MAX_NEW_TOKENS = 1024
MAX_ALIGN_SECONDS = 300
ALIGNER_LANGUAGES = {
    "zh", "en", "yue", "fr", "de", "it", "ja", "ko", "pt", "ru", "es"
}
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
    "fil": "Filipino",
    "fi": "Finnish",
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
_LANGUAGE_ALIASES = {"cmn": "zh", "tl": "fil"}
_LANGUAGE_CODE_BY_NAME = {
    name.lower(): code
    for code, name in LANGUAGE_CODES.items()
    if code not in _LANGUAGE_ALIASES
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
processor = None
inference_lock = threading.Lock()
aligner_model = None
aligner_processor = None
aligner_load_lock = threading.Lock()


@app.on_event("startup")
def load_model():
    global model, processor
    import torch
    from transformers import Qwen3ASRForConditionalGeneration, Qwen3ASRProcessor

    device = "cuda:0" if torch.cuda.is_available() else "cpu"
    dtype = torch.bfloat16 if device.startswith("cuda") else torch.float32
    logger.info("loading %s on %s", MODEL_PATH, device)
    loaded_processor = Qwen3ASRProcessor.from_pretrained(MODEL_PATH)
    loaded_model = Qwen3ASRForConditionalGeneration.from_pretrained(
        MODEL_PATH,
        dtype=dtype,
        device_map=device,
        use_kernels=False,
    )
    processor, model = loaded_processor, loaded_model
    logger.info("model loaded")


def load_aligner():
    """Loads the pinned local forced-aligner checkpoint without remote code."""
    global aligner_model, aligner_processor
    if aligner_model is not None and aligner_processor is not None:
        return
    with aligner_load_lock:
        if aligner_model is not None and aligner_processor is not None:
            return
        import torch
        from transformers import AutoModelForTokenClassification, AutoProcessor

        device = "cuda:0" if torch.cuda.is_available() else "cpu"
        dtype = torch.bfloat16 if device.startswith("cuda") else torch.float32
        logger.info("loading forced aligner %s on %s", ALIGNER_MODEL_PATH, device)
        loaded_processor = AutoProcessor.from_pretrained(
            ALIGNER_MODEL_PATH,
            local_files_only=True,
            trust_remote_code=False,
        )
        loaded_model = AutoModelForTokenClassification.from_pretrained(
            ALIGNER_MODEL_PATH,
            dtype=dtype,
            device_map=device,
            use_kernels=False,
            local_files_only=True,
            trust_remote_code=False,
        )
        aligner_processor, aligner_model = loaded_processor, loaded_model
        logger.info("forced aligner loaded")


def aligner_language_code(code):
    if not isinstance(code, str):
        return None
    normalized = code.strip().lower().replace("_", "-")
    if not normalized:
        return None
    base = normalized.split("-")[0]
    base = {"cmn": "zh"}.get(base, base)
    return base if base in ALIGNER_LANGUAGES else None


def align_words(audio_base64, language, text):
    code = aligner_language_code(language)
    if code is None:
        raise ValueError(f"unsupported aligner language: {language}")
    if not isinstance(text, str) or not text.strip():
        return code, []
    samples, rate = decode_audio(audio_base64)
    if rate <= 0:
        raise ValueError("invalid audio sample rate")
    if len(samples) / rate > MAX_ALIGN_SECONDS:
        raise ValueError("audio clip exceeds 300 seconds")
    if rate != 16000:
        import librosa

        samples = librosa.resample(samples, orig_sr=rate, target_sr=16000)
    load_aligner()
    import torch

    name = language_name(code)
    inputs, word_lists = aligner_processor.prepare_forced_aligner_inputs(
        audio=samples,
        transcript=text,
        language=name,
    )
    inputs = inputs.to(aligner_model.device, aligner_model.dtype)
    with torch.inference_mode():
        outputs = aligner_model(**inputs)
    timestamps = aligner_processor.decode_forced_alignment(
        logits=outputs.logits,
        input_ids=inputs["input_ids"],
        word_lists=word_lists,
        timestamp_token_id=aligner_model.config.timestamp_token_id,
    )[0]
    words = []
    for item in timestamps:
        start_ms = max(0, round(float(item["start_time"]) * 1000))
        end_ms = max(start_ms, round(float(item["end_time"]) * 1000))
        words.append(
            {
                "text": str(item.get("text", "")),
                "start_ms": start_ms,
                "end_ms": end_ms,
            }
        )
    return code, words


@app.post("/v1/align")
async def align_endpoint(request: Request):
    try:
        payload = await request.json()
        if not isinstance(payload, dict):
            raise ValueError("invalid alignment request")
        audio = payload.get("audio")
        language = payload.get("language")
        text = payload.get("text")
        if not isinstance(audio, str) or not audio:
            raise ValueError("no audio content found")
        if not isinstance(language, str) or not language:
            raise ValueError("language is required")
        if not isinstance(text, str):
            raise ValueError("text is required")
        code, words = await asyncio.to_thread(align_words, audio, language, text)
    except ValueError as error:
        raise HTTPException(status_code=400, detail=str(error)) from error
    except Exception as error:
        # Never log or echo transcript/audio content.
        logger.error("forced alignment failed (%s)", type(error).__name__)
        raise HTTPException(status_code=500, detail="forced alignment failed") from error
    return {"language": code, "words": words}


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
    if normalized in LANGUAGE_CODES:
        return LANGUAGE_CODES[normalized]
    base = normalized.split("-")[0]
    return LANGUAGE_NAMES.get(base) or LANGUAGE_CODES.get(base)


def language_code(name):
    if not isinstance(name, str):
        return None
    normalized = name.strip().lower().replace("_", "-")
    if not normalized:
        return None
    if normalized in LANGUAGE_CODES:
        return _LANGUAGE_ALIASES.get(normalized, normalized)
    if normalized in _LANGUAGE_CODE_BY_NAME:
        return _LANGUAGE_CODE_BY_NAME[normalized]
    canonical = LANGUAGE_NAMES.get(normalized)
    if canonical is not None:
        return _LANGUAGE_CODE_BY_NAME.get(canonical.lower())
    base = normalized.split("-")[0]
    if base in LANGUAGE_CODES:
        return _LANGUAGE_ALIASES.get(base, base)
    canonical = LANGUAGE_NAMES.get(base)
    if canonical is None:
        return None
    return _LANGUAGE_CODE_BY_NAME.get(canonical.lower())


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
                elif audio_base64 is None:
                    language = None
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

    samples, rate = decode_audio(audio_base64)
    if rate != 16000:
        import librosa

        samples = librosa.resample(samples, orig_sr=rate, target_sr=16000)
    inputs = processor.apply_transcription_request(
        audio=samples,
        language=language,
        prompt=context,
        return_tensors="pt",
    )
    inputs = inputs.to(model.device).to(model.dtype)
    with inference_lock:
        generated = model.generate(
            **inputs,
            max_new_tokens=MAX_NEW_TOKENS,
            return_dict_in_generate=True,
            output_scores=True,
        )
    prompt_length = inputs["input_ids"].shape[1]
    token_ids = generated.sequences[:, prompt_length:]
    tokenizer = processor.tokenizer
    decoded = tokenizer.batch_decode(
        token_ids,
        skip_special_tokens=True,
        clean_up_tokenization_spaces=False,
    )[0]
    parsed = processor.parse_output(decoded)
    text = parsed["transcription"]
    detected_language = parsed.get("language") or language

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
