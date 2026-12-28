"""Runtime compatibility smoke tests for vllm-qwen3-tts.

The version-pair check always runs. The real runtime import requires the
`model` extra (`uv sync --extra model`); CI runs the smoke test with the model
extra installed and the Dockerfile build also runs the import check.
"""
import importlib.util
import os
from pathlib import Path
import tomllib

import pytest

SERVICE_DIR = Path(__file__).resolve().parents[1]


def _locked_version(lock: dict, name: str):
    for package in lock["package"]:
        if package["name"] == name:
            return package["version"]
    return None


def _pinned_version(project: dict, package: str) -> str:
    model_deps = project["project"]["optional-dependencies"]["model"]
    prefix = f"{package}=="
    matches = [dep[len(prefix):] for dep in model_deps if dep.startswith(prefix)]
    assert len(matches) == 1, f"{package} must be pinned with =="
    return matches[0]


def test_vllm_and_vllm_omni_are_pinned_aligned():
    """vLLM-Omni must share vLLM's pinned release in pyproject and uv.lock."""
    project = tomllib.loads((SERVICE_DIR / "pyproject.toml").read_text())
    vllm_version = _pinned_version(project, "vllm")
    omni_version = _pinned_version(project, "vllm-omni")
    assert vllm_version == omni_version

    lock = tomllib.loads((SERVICE_DIR / "uv.lock").read_text())
    assert _locked_version(lock, "vllm") == vllm_version
    assert _locked_version(lock, "vllm-omni") == omni_version


def test_real_vllm_omni_runtime_imports():
    """Import the real runtime and TTS APIs; catches version API regressions."""
    if (
        importlib.util.find_spec("vllm") is None
        or importlib.util.find_spec("vllm_omni") is None
    ):
        message = "model extra not installed; run `uv sync --extra model`"
        if os.environ.get("SAP_REQUIRE_MODEL_RUNTIME") == "1":
            pytest.fail(message)
        pytest.skip(message)

    project = tomllib.loads((SERVICE_DIR / "pyproject.toml").read_text())
    expected = _pinned_version(project, "vllm")
    assert expected == _pinned_version(project, "vllm-omni")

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

    assert vllm.__version__.split("+")[0] == expected
    assert vllm_omni.__version__.split("+")[0] == expected
    assert AsyncOmni is AsyncOmniImpl
    assert Omni is not None
    assert Qwen3TTSConfig is not None
    assert Qwen3TTSPromptEmbedsBuilder is not None
