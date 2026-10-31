"""asr-primary: Qwen3-ASR served via vLLM with OpenAI-compatible endpoint."""
import os
import time
import logging
from typing import Optional

import uvicorn
from fastapi import FastAPI, HTTPException
from pydantic import BaseModel

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger(__name__)

app = FastAPI(title="asr-primary")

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
    prompt_tokens_details: Optional[dict] = None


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

        # Cached-token count: vLLM exposes `num_cached_tokens` on RequestOutput
        # (v0.6+). Older versions lack it; default to 0 rather than crash.
        cached_tokens = 0
        num_cached = getattr(result, "num_cached_tokens", None)
        if num_cached is not None:
            try:
                cached_tokens = int(num_cached)
            except (TypeError, ValueError):
                cached_tokens = 0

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
                prompt_tokens_details={"cached_tokens": cached_tokens},
            ),
        )
    except Exception as e:
        logger.error(f"Transcription failed: {e}")
        raise HTTPException(status_code=500, detail=f"Transcription failed: {str(e)}")


if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    uvicorn.run(app, host="0.0.0.0", port=port)
