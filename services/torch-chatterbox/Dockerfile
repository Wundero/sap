FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04
COPY --from=ghcr.io/astral-sh/uv:latest /uv /uvx /bin/
RUN apt-get update && apt-get install -y --no-install-recommends curl \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
ENV UV_COMPILE_BYTECODE=1
ENV UV_LINK_MODE=copy
COPY pyproject.toml uv.lock .python-version ./
RUN uv sync --frozen --no-dev --extra model
# Pre-fetch the pkuseg tokenizer model at build time so runtime inference is offline.
RUN uv run --frozen --no-dev --extra model python -c "from spacy_pkuseg import pkuseg; pkuseg()"
COPY telemetry.py serve.py .
ENV HF_HUB_OFFLINE=1
ENV MODEL_PATH=/models/chatterbox-multilingual-v3
ENV FINETUNE_PATH=/models/chatterbox-finetunes
ENV PORT=8000
EXPOSE 8000
HEALTHCHECK --interval=30s --timeout=10s --retries=3 \
    CMD curl -f http://localhost:8000/health || exit 1
CMD ["uv", "run", "--frozen", "--no-dev", "--extra", "model", "uvicorn", "serve:app", "--host", "0.0.0.0", "--port", "8000"]
