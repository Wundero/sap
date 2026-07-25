"""asr-primary: Qwen3-ASR served via vLLM. Stub — not yet implemented."""
import uvicorn
from fastapi import FastAPI

app = FastAPI(title="asr-primary")

@app.get("/health")
async def health():
    return {"status": "ok", "model_loaded": False}

if __name__ == "__main__":
    uvicorn.run(app, host="0.0.0.0", port=8000)
