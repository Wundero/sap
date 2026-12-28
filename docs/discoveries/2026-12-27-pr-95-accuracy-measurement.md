# Discoveries — PR #95: Accuracy measurement and baselines

### Accuracy measurement and baselines (issue #43)

- **Metrics need timing and speaker metadata, reported only when present**: report
  computes frame-based DER (10 ms frames, optimal speaker assignment over intersecting
  speech), speaker-attributed WER (hypothesis words are attributed with diarization
  turns when recorded, mapped to reference speakers by maximum temporal overlap, or by
  reference-turn timing otherwise), and word/turn timestamp accuracy. Items lacking
  speaker labels, timed turns, or word timings omit the corresponding metrics instead
  of reporting a misleading score. All-zero model word timings are treated as absent
  because capture synthesizes zero timestamps when a model returns no word times.
- **Mixed-language items are split per language**: speaker-attributed WER and word/turn
  timestamp errors are partitioned by reference segment language, and each hypothesis
  word is normalized with the language of the reference turn at its midpoint. Diarization
  metrics for multi-language items are computed on each language's time spans instead of
  adding the whole recording to every language group. This avoids duplicate timestamps,
  duplicate speech time, and avoidable normalization mismatches; unsupported groups count
  items once per item/language instead of once per segment.
- **Model versions and hardware travel with saved runs and reports**: `RunRecord` now
  records an optional `hardware` string (`--hardware` on `run`/`e2e`), and reports
  include `models` (name/kind/version/weight/languages), `hardware`, `diarization`, and
  an aggregate `rover` summary. `e2e` now accepts `--hardware` in its CLI parser and
  persists it on the saved run. `eval/tools/aggregate_baseline.py` refuses measured
  baselines without model versions and a concrete non-synthetic hardware description
  (model plus runtime/driver), and requires the ROVER summary whenever a consensus
  system exists.
- **ROVER tuning recommendations stay on dev data**: the report emits
  `keep_rover_default` / `reconsider_rover_default` only for a `dev` split whose items
  allow tuning. Test-split and other reports label the recommendation `diagnostic_only`
  so test data is never presented as a tuning decision.
- **Synthetic fixture baseline is labelled, not a measurement**: checked-in
  `eval/baselines/synthetic-fixture.json` comes from hand-written transcripts/turns in
  `eval/baselines/fixtures/` to exercise scoring and demonstrate ROVER beating each
  synthetic model. The real RTX 4090 `corpus-1` baseline remains pending and requires
  the acquired corpus and running model services; issue #43 stays open until that run
  is committed.
- **Split and source independence in `corpus-v1`**: dedicated test-only FLEURS clips
  feed the composed code-switching item, while single-source composed/derived items
  (long repeats, noisy/speakerphone transforms) keep the source session and split.
  Acquisition now rejects composed/derived items that cross dev/test splits and rejects
  therapy/clinical/medical items unless they declare a synthetic, acted, or explicitly
  permitted recording source (PriMock57 is tagged `acted_mock`).
- **Synthetic noisy and speakerphone transforms**: FLEURS does not provide noisy-room or
  speakerphone recordings; the spec derives deterministic pink-noise and band-limited
  compressed versions of test clips with ffmpeg, keeps their human-verified text, and
  records `derivation`/`derived_from`/`microphone` tags while staying in the source
  session.
