FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04
COPY --from=ghcr.io/astral-sh/uv:latest /uv /uvx /bin/
RUN apt-get update && apt-get install -y --no-install-recommends \
        curl libsndfile1 libgomp1 gcc python3-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
ENV UV_COMPILE_BYTECODE=1
ENV UV_LINK_MODE=copy
COPY pyproject.toml uv.lock .python-version ./
RUN uv sync --frozen --no-dev --extra model
COPY telemetry.py serve.py .

ENV MODEL_PATH=/models/qwen3-asr-1.7b
ENV PORT=8000
EXPOSE 8000
HEALTHCHECK --interval=15s --timeout=5s --start-period=120s --retries=10 \
  CMD curl -f http://localhost:8000/health || exit 1
CMD ["uv", "run", "--frozen", "--no-dev", "--extra", "model", "uvicorn", "serve:app", "--host", "0.0.0.0", "--port", "8000"]
