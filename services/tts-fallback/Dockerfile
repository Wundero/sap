FROM nvidia/cuda:12.4-runtime-ubuntu22.04
WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt
COPY serve.py .
ENV MODEL_PATH=/models/chatterbox-multilingual-v3
ENV FINETUNE_PATH=/models/chatterbox-finetunes
ENV PORT=8000
EXPOSE 8000
HEALTHCHECK --interval=30s --timeout=10s --retries=3 \
    CMD curl -f http://localhost:8000/health || exit 1
CMD ["uvicorn", "serve:app", "--host", "0.0.0.0", "--port", "8000"]
