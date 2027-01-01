# Issue 129 Open Datasets Acquisition Framework Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an offline-verifiable bulk speech acquisition framework for #129: a pinned source spec with per-language size caps and licence policy, a dry-run report, dropped-source documentation, and a sharded training-index export with shared allowed-use and leakage safeguards.

**Architecture:** Keep acquisition tooling in Python beside `eval/tools/acquire_pilot.py`. A new `eval/tools/acquire_bulk.py` validates `eval/acquisition/training-v1.json`, renders a no-network dry-run report, and exports JSONL index shards from manifest items or bulk index rows. It reuses `acquire_pilot.ALLOWED_USES` and adds the #129 licence policy. Documentation records source decisions, dry-run numbers, manual download steps, and coverage updates.

**Tech Stack:** Python 3 stdlib (`json`, `argparse`, `shutil`, `unittest`), existing `eval/tools/acquire_pilot.py`, Markdown docs. No new dependencies; no network or bulk downloads in CI.

**Spec:** `eval/acquisition/training-v1.json`, `eval/COVERAGE.md`, issue #129, and the user's licence policy update.

## Global Constraints

- Auto-approved licences only: `CC-BY-3.0`, `CC-BY-4.0`, `CC-BY-SA-4.0`, `MIT`, `Apache-2.0`; anything else is `needs_review`. CC-BY-SA 4.0 is now allowed and the policy change must be noted.
- No bulk dataset downloads and no CI downloads. Audio, transcripts, and indexes stay outside git.
- Training exports must enforce the shared allowed-use rule (`training` required, no override flag), exclude `test` splits, golden items, and every clip from their sessions, and cannot be bypassed by a flag.
- English, French, Spanish are enabled first; source/language rows carry hours, bytes, cap hours, cap bytes, transcript type, licence review status, adapter, and pinned revision.
- Attribution is written with every export; blocked video IDs are dropped from later exports.

## Review Focus

- A dev item shares a session or video ID with a golden/test item: export must drop the whole session, not only the golden row.
- A source has an unapproved component licence (CC0/unknown) or stale review status: export drops it as `license_needs_review`, dry-run marks it, and validation rejects a mismatched status.
- A duplicate audio/video/LibriVox ID appears in two sources, including one dropped earlier: dedupe keeps the first surviving row and reports the duplicate.
- Export inputs with unknown or narrow allowed uses, a therapy/medical YouTube row without screening, or blocked video IDs: all are excluded with explicit reasons and no override flag.
- Disk caps: per-source/language planned bytes are capped and the total is checked against `max_disk_bytes` and optional free space.

---

### Task 1: Licence policy helper and tests

**Files:**
- Modify: `eval/tools/acquire_pilot.py`
- Test: `eval/tools/test_acquire_bulk.py`

**Interfaces:**
- Produces: `acquire_pilot.APPROVED_LICENSES`, `acquire_pilot.normalize_spdx(value: str) -> str`, `acquire_pilot.license_review_status(source: dict) -> str` returning `"approved"` or `"needs_review"`.

- [ ] Write failing tests in `test_acquire_bulk.py` for CC-BY-SA-4.0 approved, lowercase/spacing normalization, CC0/CC-BY-NC `needs_review`, incomplete review `needs_review`, component `needs_review`.
- [ ] Run `python3 -m unittest discover -s eval/tools -p 'test_acquire_bulk.py'` and verify missing-attribute failure.
- [ ] Add the constants/helpers to `acquire_pilot.py`; verify pass.

### Task 2: Bulk spec, validation, adapters registry, dry-run

**Files:**
- Create: `eval/acquisition/training-v1.json`
- Create: `eval/tools/acquire_bulk.py`
- Test: `eval/tools/test_acquire_bulk.py`

**Interfaces:**
- Produces: `validate_spec(spec: dict) -> dict`, `dry_run(spec: dict, data_dir: str | None = None) -> dict`, `render_dry_run_markdown(report: dict) -> str`, `BULK_ADAPTERS`.
- Spec has sources `yodas3`, `granary-yodas`, `granary-voxpopuli`, `loquacious`, `mls`, `icsi`, `ami-remaining`, `fleurs-train`, `simsamu`, `fareez`, `peoples-speech-sa`; each has pinned revision, adapter, licence + review status, transcript type, allowed uses, per-language hours/bytes/caps for en/fr/es.
- Dry-run rows report planned hours/bytes = min(source, cap), licence status, transcript type, adapter; totals split approved/needs_review; checks `max_disk_bytes`; optional free-space check when data dir exists.

- [ ] Write failing tests for spec validation (unknown adapter, unpinned HF revision, mismatched license status, missing cap/hours, missing training use), dry-run planned caps/totals/disk cap, and markdown output.
- [ ] Run tests and verify failure.
- [ ] Add spec and minimal `acquire_bulk.py`; verify pass.

### Task 3: Sharded training export with safeguards

**Files:**
- Modify: `eval/tools/acquire_bulk.py`
- Test: `eval/tools/test_acquire_bulk.py`
- Create: `eval/acquisition/training-blocklist.json`

**Interfaces:**
- Produces: `collect_export_entries(spec, manifest=None, index_rows=None)`, `select_training_entries(...) -> (selected, dropped)`, `write_training_export(output_dir, selected, spec, dropped) -> dict`.
- Export row fields: `schema_version`, `id`, `source_id`, `session_id`, `video_id`, `language`, `licence`, `attribution`, `allowed_uses`, `transcript_type`, `duration_ms`, `audio`, `transcript`, `dedupe_key`, `youtube_screen`.
- Filters: allowed-use training (shared helper), test/golden session exclusion, blocklist by video/session/item ID, transcript type filter, bad transcript, wrong language, music, silence, media/YouTube therapy screening, dedupe by video/LibriVox/audio hash.
- Outputs: `index/part-NNNNN.jsonl` shards, `index-manifest.json` with SHA-256 per shard, `ATTRIBUTION.md`, `export-report.json` with drop counts by reason and source.

- [ ] Write failing tests: no test/golden item or same-session dev clip exported; golden session clips excluded; blocklist video ID dropped on later export; missing/narrow training use dropped; needs_review licence dropped; bad/empty transcript, wrong language, music, silence, therapy/medical YouTube, unscreened YouTube dropped; duplicate video/LibriVox/audio dropped; transcript type filter; attribution only selected sources; shards respect `shard_max_entries`; CLI `--export` writes files.
- [ ] Run tests and verify failure.
- [ ] Implement filtering/exporting minimally; verify pass.

### Task 4: Dry-run report, dropped sources, docs, discovery

**Files:**
- Create: `docs/training-acquisition-dry-run.md` (generated from dry-run)
- Create: `eval/DROPPED_SOURCES.md`
- Modify: `eval/COVERAGE.md`
- Modify: `eval/README.md`
- Create: `docs/discoveries/2026-12-30-issue-129-open-datasets.md`

- [ ] Generate dry-run report from the spec and commit it with concrete paths/numbers.
- [ ] Document dropped sources (Granary YouTube-Commons, Seamless Interaction NC, GigaSpeech terms, Fisher/Switchboard/CALLHOME paid) and policy change reinstating People's Speech CC-BY-SA 4.0.
- [ ] Update COVERAGE with bulk sources, licence reviews (YODAS v3 card/tag mismatch, Fareez figshare CC0 vs article CC BY 4.0, CC0 components needing review), closed/candidate gaps, and manual remaining steps/size caps.
- [ ] Run all eval Python tests, fmt/lint checks touched packages, commit atomically, push, open PR with `Refs #129`.
