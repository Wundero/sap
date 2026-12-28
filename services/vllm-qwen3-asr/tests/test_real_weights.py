"""Opt-in real-weight keyterm biasing check; skipped unless weights are provided."""
import base64
import os
import sys
from pathlib import Path

import pytest

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))
import serve  # noqa: E402

MODEL_PATH = os.environ.get("SAP_QWEN3_ASR_MODEL_PATH")


@pytest.mark.skipif(not MODEL_PATH, reason="set SAP_QWEN3_ASR_MODEL_PATH to run")
def test_keyterms_improve_recall_without_inserting_unspoken_terms(monkeypatch):
    fixture = Path(__file__).parent / "fixtures" / "brivaracetam-16k.wav"
    audio = base64.b64encode(fixture.read_bytes()).decode()
    monkeypatch.setattr(serve, "MODEL_PATH", MODEL_PATH)
    monkeypatch.setattr(serve, "model", None)
    monkeypatch.setattr(serve, "processor", None)
    serve.load_model()
    try:
        baseline, _, _ = serve.transcribe(audio, "English", "")
        guidance = (
            "Use these key terms for guidance: "
            "brivaracetam,carbamazepine,phenytoin"
        )
        biased, _, _ = serve.transcribe(audio, "English", guidance)
    finally:
        serve.model = None
        serve.processor = None

    assert "brivaracetam" not in baseline.lower()
    assert "brivaracetam" in biased.lower()
    assert "carbamazepine" not in biased.lower()
    assert "phenytoin" not in biased.lower()
