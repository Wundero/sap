# Discoveries — PR #100: fix(deps): constrain setuptools below 81 for vllm-qwen3-tts

## vLLM setuptools constraint (2026-12-28)

- **setuptools stays below 81 for `vllm-qwen3-tts`**: `vllm` 0.35.0 and 0.36.0 both require `setuptools<81,>=78.1.1` on Python >3.11. Bumping setuptools to 84.1.0 makes `uv` backtrack on Python 3.12 to `vllm 0.8.5.post1`, `vllm-omni 0.11.0rc1`, and `torch 2.6.0` and drags in 52 extra packages, so `services/vllm-qwen3-tts/pyproject.toml` constrains `setuptools<81` and keeps 80.10.2 until vLLM relaxes its pin.
