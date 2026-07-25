# Stub — see plans/02-model-services.md Task 1 for full spec
FROM nvidia/cuda:12.4-runtime-ubuntu22.04
WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt
COPY serve.py .
ENV MODEL_PATH=/models/qwen3-asr-1.7b
CMD ["uvicorn", "serve:app", "--host", "0.0.0.0", "--port", "8000"]
