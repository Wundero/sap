FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04
COPY --from=ghcr.io/astral-sh/uv:latest /uv /uvx /bin/
RUN apt-get update && apt-get install -y --no-install-recommends \
        curl gcc g++ libgomp1 \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
ENV UV_COMPILE_BYTECODE=1
ENV UV_LINK_MODE=copy
COPY pyproject.toml uv.lock .python-version ./
COPY orjson_compat ./orjson_compat
RUN uv sync --frozen --no-dev --extra model
# Fail image builds if the pinned vLLM/vLLM-Omni pair cannot import together.
RUN CUDA_VISIBLE_DEVICES="" uv run --frozen --no-dev --extra model python -c \
    "import vllm, vllm_omni; from vllm_omni import AsyncOmni, Omni; assert vllm.__version__ == vllm_omni.__version__ == '0.34.0'"
COPY telemetry.py serve.py .
ENV MODEL_PATH=/models/qwen3-tts-1.7b
ENV PORT=8000
ENV VLLM_USE_FLASHINFER_SAMPLER=0
EXPOSE 8000
HEALTHCHECK --interval=30s --timeout=10s --retries=3 \
    CMD curl -f http://localhost:8000/health || exit 1
CMD ["uv", "run", "--frozen", "--no-dev", "--extra", "model", "uvicorn", "serve:app", "--host", "0.0.0.0", "--port", "8000"]
