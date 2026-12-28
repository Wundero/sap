# PR #97 merge with model provenance

- **Combined transcript metadata**: `Transcript` carries `model_provenance` and
  `skipped_speaker_ids`; `Utterance` carries QA fields and keyterms. ROVER preserves
  multi-model provenance while applying the QA threshold wrapper, and new provenance test
  fixtures include the QA utterance defaults.
- **Docs keep both sections**: `docs/transcripts.md` documents agreement metadata and
  model provenance side by side.
