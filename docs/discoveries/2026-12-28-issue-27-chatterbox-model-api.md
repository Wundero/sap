# Chatterbox model API / offline Chinese tokenizer (issue #27)

- **Offline Cangjie mapping**: `chatterbox-tts` 0.1.7 `MTLTokenizer` calls
  `hf_hub_download(repo_id="ResembleAI/chatterbox", filename="Cangjie5_TC.json",
  cache_dir=checkpoint_dir)`, which expects the Hugging Face cache layout and ignores the
  flat `checkpoint_dir/Cangjie5_TC.json`. Under `HF_HUB_OFFLINE=1` the converter silently
  failed and Chinese synthesis degraded to raw characters. `serve.py` now redirects that
  lookup to the flat staged file (falling back to `MODEL_PATH` for finetune directories)
  and rejects a loaded engine whose Cangjie map is empty, so a missing file fails loudly
  instead of degrading.
- **Checkpoint switching**: loads and engine swaps are serialized with a re-entrant lock,
  and the previous engine is released with `torch.cuda.empty_cache()` before loading the
  next checkpoint so two checkpoints are not held in VRAM at once.
- **Validated on GPU**: offline load (`HF_HUB_OFFLINE=1`, empty `HF_HOME`, flat staged
  weights with no Hugging Face cache directory) on an RTX 4090 loaded the general
  checkpoint with 99,228 Cangjie entries and synthesized both English and Chinese requests
  to streamed PCM/WAV chunks via `serve.synthesize`. Language finetune weights were not
  staged, so finetune inference itself was not run.
