# Discoveries — issue #129 PR #191 review fixes

- **Dedupe checks every key:** a row can carry `dedupe_key`, `video_id`, `librivox_id`,
  and audio SHA-256. Checking only the highest-priority key missed overlaps when the
  explicit key differed but a video/LibriVox/audio key matched; all keys are now checked
  and added together.
- **Split retained on rows:** test-split index rows with no `session_id` previously
  escaped the session-based exclusion. Entries now keep `split` and explicitly drop
  `split == "test"` even when the session is null.
- **Safeguards cannot be omitted:** `--export` defaults the golden manifest to
  `eval/golden/golden-v1.json`, defaults the blocklist to the spec's `blocklist_path` (or
  the repository blocklist), and errors if either file is missing. Empty exports fail
  before creating output.
- **No language widening:** `--language` must be a subset of the spec's
  `enabled_languages`; requesting a disabled language errors.
- **Output paths:** dry-run/README paths now derive `index/`, `ATTRIBUTION.md`, and
  `export-report.json` from the spec `output_dir` (default under `data_dir`), matching
  what `--export` writes.
- **Component licences preserved:** public rows keep `license.components`, and the
  attribution generator emits the CC-BY-SA 4.0 share-alike notice when any component
  (not only the top-level licence) is share-alike.
- **Count correction:** the dry-run enabled-row count is 19 (14 approved + 5
  needs_review), fixed in COVERAGE and the discovery note.
- **Validation:** Python test suite passes all 37 `test_acquire_bulk.py` cases and the
  full eval-tools suite (93 tests) after the fixes; no bulk downloads and no CI changes.
