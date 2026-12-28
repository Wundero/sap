# Discoveries — PR #84: Single-model evaluation mode

### Single-model evaluation mode (issue #57)

- **Protocols, not model families**: model `kind` values are now wire protocols
  (`qwen_chat`, `onnx_asr`, `onnx_asr_source`, `onnx_diarization`) with the old
  `primary`/`secondary`/`tertiary`/`diarization` names accepted as aliases. Unknown names
  deserialize as `ModelKind::Custom` and resolve through the public `ModelProvider` trait;
  `ModelConfig.manifest` is the clean selection hook for the model registry (#34), and the
  built-in HTTP provider rejects it with an actionable error until a manifest-backed
  provider is registered. A `ModelProvider` also supplies diarizers, so `run --task
  diarization` uses the same corpus, filters, resume, and metric hooks.
- **Single-model runs skip consensus**: `EvaluationMode::Single` runs the one selected model
  and records only that model system, while `Consensus` stays the default for existing
  configs. `run --model <name>` selects one model from a multi-model file and switches to
  single mode. Old saved runs deserialize with defaults (`asr`, `consensus`, `given`,
  no timings or diarization) so previous baselines still compare.
- **Language detection is measured for auto runs**: `LanguageMode::Auto` omits the expected
  language from `TranscribePolicy`. Reports compare the model-reported chunk language with
  the single reference language for auto-detected runs and print per-language counts and
  accuracy; given-language runs omit detection stats because clients echo the hint.
- **Resume uses atomic per-item writes**: `run` writes the full record atomically after
  every completed item and resumes by default when the output exists, skipping any item
  present in every expected system. Resume refuses mismatched corpus version, selected
  item set/filters, stage, mode, language mode, window, settings, or model specs;
  `--overwrite` starts fresh. Peak GPU memory is sampled in the background with
  `nvidia-smi` (global device maximum in MiB), persisted on every progress write, and
  merged with any peak saved by an interrupted run; the field is omitted when no probe is
  available. Latency and audio duration are recorded per item so reports can compute RTF
  and mean/median/p95 latency without rerunning models.
- **Side-by-side comparison**: `compare --run a.json --run b.json ...` reuses the same
  scoring function as `report`, picks each run's consensus when present or its sole model
  otherwise, and emits per-group WER plus performance/detection summaries in text or JSON.
  Shared CLI parsing and filter helpers are public for #58.
- **Acceptance in single-model mode**: `check_local_acceptance.py` applies thresholds
  directly to the sole model when the report has no consensus system, while full
  multi-model acceptance still requires all configured models and the consensus gap. It
  also retains externalized reference loading through `--data-dir`.
