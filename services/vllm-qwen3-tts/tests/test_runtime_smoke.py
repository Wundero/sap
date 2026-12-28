"""Runtime compatibility smoke tests for vllm-qwen3-tts.

The version-pair check always runs. The real runtime import requires the
`model` extra (`uv sync --extra model`); the Dockerfile build also runs the
import check so an incompatible vLLM/vLLM-Omni pair fails the image build.
"""
import importlib.util
from pathlib import Path
import tomllib

import pytest

SERVICE_DIR = Path(__file__).resolve().parents[1]


def _locked_version(lock: dict, name: str):
    for package in lock["package"]:
        if package["name"] == name:
            return package["version"]
    return None


def test_vllm_and_vllm_omni_are_pinned_aligned():
    """vLLM-Omni must share vLLM's major.minor version."""
    project = tomllib.loads((SERVICE_DIR / "pyproject.toml").read_text())
    model_deps = project["project"]["optional-dependencies"]["model"]
    assert "vllm==0.34.0" in model_deps
    assert "vllm-omni==0.34.0" in model_deps

    lock = tomllib.loads((SERVICE_DIR / "uv.lock").read_text())
    assert _locked_version(lock, "vllm") == "0.34.0"
    assert _locked_version(lock, "vllm-omni") == "0.34.0"


def test_real_vllm_omni_runtime_imports():
    """Import the real runtime and TTS APIs; catches version API regressions."""
    if (
        importlib.util.find_spec("vllm") is None
        or importlib.util.find_spec("vllm_omni") is None
    ):
        pytest.skip("model extra not installed; run `uv sync --extra model`")

    import vllm
    import vllm_omni
    from vllm_omni import AsyncOmni, Omni
    from vllm_omni.entrypoints.async_omni import AsyncOmni as AsyncOmniImpl
    from vllm_omni.model_executor.models.qwen3_tts.configuration_qwen3_tts import (
        Qwen3TTSConfig,
    )
    from vllm_omni.model_executor.models.qwen3_tts.prompt_embeds_builder import (
        Qwen3TTSPromptEmbedsBuilder,
    )

    assert vllm.__version__.split("+")[0] == "0.34.0"
    assert vllm_omni.__version__.split("+")[0] == "0.34.0"
    assert AsyncOmni is AsyncOmniImpl
    assert Omni is not None
    assert Qwen3TTSConfig is not None
    assert Qwen3TTSPromptEmbedsBuilder is not None
