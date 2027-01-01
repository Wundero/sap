# Discoveries — corpus-v1 acquisition mirrors and resumability

- **AMI upstream mirror is intermittently unavailable**: the Edinburgh
  `AMICorpusMirror` endpoint returned `503 Service Unavailable` for many requests
  (roughly 20–30% of attempts succeeded), so the initial corpus-v1 acquisition stopped
  partway through `ami-full`.
- **Alternate AMI sources**: `ami-full` now uses the pinned
  `ggfox00000/dia-AMICorpus-all` Hugging Face mirror revision
  `a249db53de253a3a0a864c93a51d613159dfec7c` for Mix-Headset WAVs with the Edinburgh URL
  as fallback. `ami-array` streams `Array1-01.tar.gz` from OpenSLR mirrors
  (`openslr.trmal.net`, `openslr.elda.org`, `openslr.org`) and extracts only the two
  requested meetings instead of downloading the per-meeting upstream URLs.
- **Retries and item checkpoints**: transient HTTP (408/425/429/5xx) and connection
  failures are retried with exponential backoff. Every completed item is checkpointed in
  the external data directory, and rerunning loads that checkpoint before acquiring, so
  partial progress is not lost. The checkpoint is removed after the final manifest and
  coverage report are written.
- **Acquisition result**: `corpus-1` completed with 379 items (137 dev, 242 test),
  covering 39 languages across FLEURS, AISHELL-4, AMI full/array, SUMM-RE, PriMock57,
  composed mixed/long items, and derived noisy/speakerphone variants. `--verify-only`
  verified all 379 item file sets. The 11 reported coverage gaps match the configured
  gaps in `eval/COVERAGE.md` (fr/es conversation/medium/distant/clinical and hi/ko
  multi-speaker).
- **Local artifacts**: generated `eval/corpus/corpus-v1.json` and
  `eval/corpus/coverage-v1.json` contain transcripts and are intentionally kept out of
  git along with the external data directory.
