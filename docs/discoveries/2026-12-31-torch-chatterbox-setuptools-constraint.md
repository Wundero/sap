# Discoveries — PR #102: torch-chatterbox setuptools constraint

## Chatterbox setuptools constraint (2026-12-31)

- **setuptools stays below 81 for `torch-chatterbox`**: the Dependabot bump to 84.1.0 breaks the `model` extra at runtime. `chatterbox-tts` 0.1.7 imports `perth` in `chatterbox/mtl_tts.py` and constructs `perth.PerthImplicitWatermarker()`; `resemble-perth` 1.0.1 imports `from pkg_resources import resource_filename` in `perth/perth_net/__init__.py`.
- **Evidence**: setuptools 84.1.0 wheels contain no `pkg_resources` (80.10.2 ships it). With 84.1.0, importing `perth.perth_net` fails with `ModuleNotFoundError: No module named 'pkg_resources'`; `perth/__init__.py` catches the `ImportError` and sets `PerthImplicitWatermarker = None`, so Chatterbox model construction fails with `TypeError: 'NoneType' object is not callable`.
- **Resolution**: retain `setuptools<81` in `services/torch-chatterbox/pyproject.toml` (resolves 80.10.2) and reject the 84.1.0 bump until `resemble-perth` stops importing `pkg_resources`.
