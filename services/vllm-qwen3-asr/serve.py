"""vllm-qwen3-asr: Qwen3-ASR served via vLLM with OpenAI-compatible endpoint."""
import hmac
import os
import time
import logging
from typing import Optional

import uvicorn
from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import JSONResponse
from pydantic import BaseModel

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger(__name__)

INTERNAL_TOKEN = os.environ.get("SAP_INTERNAL_TOKEN") or None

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

# Lazy-loaded vLLM instance
llm = None
model_loaded = False


class MessageContent(BaseModel):
    type: str  # "text" or "audio"
    text: Optional[str] = None
    audio: Optional[str] = None  # base64-encoded audio


class Message(BaseModel):
    role: str
    content: list[MessageContent]


class ChatCompletionRequest(BaseModel):
    model: str = "qwen3-asr"
    messages: list[Message]
    max_tokens: Optional[int] = 1024
    temperature: Optional[float] = 0.0
    logprobs: Optional[bool] = True
    top_logprobs: Optional[int] = 5


class LogprobInfo(BaseModel):
    token: str
    logprob: float
    bytes: Optional[list[int]] = None


class TokenLogprob(BaseModel):
    token: str
    logprob: float
    top_logprobs: list[LogprobInfo]


class Choice(BaseModel):
    index: int
    message: Message
    logprobs: Optional[list[TokenLogprob]] = None
    finish_reason: str


class Usage(BaseModel):
    prompt_tokens: int
    completion_tokens: int
    total_tokens: int


class ChatCompletionResponse(BaseModel):
    id: str
    object: str = "chat.completion"
    created: int
    model: str
    choices: list[Choice]
    usage: Usage


def load_model():
    """Load vLLM model from MODEL_PATH. Called lazily on first request."""
    global llm, model_loaded
    model_path = os.environ.get("MODEL_PATH", "/models/qwen3-asr-1.7b")
    logger.info(f"Loading vLLM model from {model_path}...")
    try:
        from vllm import LLM
        llm = LLM(
            model=model_path,
            trust_remote_code=True,
            enforce_eager=True,  # Disable CUDA graphs for audio models
        )
        model_loaded = True
        logger.info("Model loaded successfully")
    except Exception as e:
        logger.error(f"Failed to load model: {e}")
        raise


@app.get("/health")
async def health():
    return {"status": "ok", "model_loaded": model_loaded}


@app.post("/v1/chat/completions")
async def chat_completions(request: ChatCompletionRequest):
    if not model_loaded:
        try:
            load_model()
        except Exception:
            pass

    if not model_loaded:
        raise HTTPException(status_code=503, detail="Model not loaded")

    # Extract audio from messages
    audio_base64 = None
    prompt_text = None
    for msg in request.messages:
        for content in msg.content:
            if content.type == "audio" and content.audio:
                audio_base64 = content.audio
            elif content.type == "text" and content.text:
                prompt_text = content.text

    if not audio_base64:
        raise HTTPException(status_code=400, detail="No audio content found in messages")

    import base64
    audio_bytes = base64.b64decode(audio_base64)

    # Use vLLM to generate with logprobs
    # Qwen3-ASR is a multimodal model that can accept audio in chat format
    try:
        sampling_params = {
            "max_tokens": request.max_tokens or 1024,
            "temperature": request.temperature or 0.0,
            "logprobs": 1 if request.logprobs else None,
            "top_logprobs": request.top_logprobs if request.logprobs else None,
        }

        # Build prompt in Qwen3-ASR format
        # The model expects a specific chat template with audio token
        from transformers import AutoProcessor
        processor = AutoProcessor.from_pretrained(
            os.environ.get("MODEL_PATH", "/models/qwen3-asr-1.7b"),
            trust_remote_code=True,
        )

        # Process audio + text into model inputs
        inputs = processor(
            audio=audio_bytes,
            text=prompt_text or "Transcribe the audio.",
            return_tensors="pt",
        )

        # vLLM generate
        outputs = llm.generate(
            prompt_token_ids=inputs.input_ids[0].tolist(),
            sampling_params=sampling_params,
        )

        result = outputs[0]

        # Build logprobs
        logprobs_list = None
        if request.logprobs and hasattr(result, 'logprobs') and result.logprobs:
            logprobs_list = []
            for token_logprob in result.logprobs:
                top_lps = []
                for lp in (token_logprob.get("top_logprobs") or []):
                    top_lps.append(LogprobInfo(
                        token=lp.get("token", ""),
                        logprob=lp.get("logprob", 0.0),
                        bytes=lp.get("bytes"),
                    ))
                logprobs_list.append(TokenLogprob(
                    token=token_logprob.get("token", ""),
                    logprob=token_logprob.get("logprob", 0.0),
                    top_logprobs=top_lps,
                ))

        return ChatCompletionResponse(
            id=f"chatcmpl-{int(time.time())}",
            created=int(time.time()),
            model=request.model,
            choices=[Choice(
                index=0,
                message=Message(role="assistant", content=[
                    MessageContent(type="text", text=result.outputs[0].text)
                ]),
                logprobs=logprobs_list,
                finish_reason=result.outputs[0].finish_reason or "stop",
            )],
            usage=Usage(
                prompt_tokens=len(result.prompt_token_ids),
                completion_tokens=len(result.outputs[0].token_ids),
                total_tokens=len(result.prompt_token_ids) + len(result.outputs[0].token_ids),
            ),
        )
    except Exception as e:
        logger.error(f"Transcription failed: {e}")
        raise HTTPException(status_code=500, detail=f"Transcription failed: {str(e)}")


if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    uvicorn.run(app, host="0.0.0.0", port=port)
