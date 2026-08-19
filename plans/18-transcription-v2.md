# Phase 18: Async Pipeline V2 — Keyterms/Prompt/Find-Replace, Diarization Enhancements, Filler Filter

**Goal**: Extend the async transcription pipeline (Phases 02–08) with the `transcription-pipeline-v2.md` additions: §12 keyterms/prompt/find-replace/premade-modes, §13 diarization enhancements (min/max speaker-count range, `speaker_labels` override, in-transcript name replacement, multi-channel diarization), §14 filler-word filtration, plus candidate-name storage in speaker enrollment (§6a) that §13.2 depends on.

**Dependencies**: Phase 02 (`asr-primary` context biasing + word timestamps), Phase 05–07 (reconciliation + QA scoring producing final segments), Phase 08 (speaker labeling incl. in-cluster enrollment storage), Phase 03 (pipeline skeleton + shared volume).

**PRD**: `prds/transcription-pipeline-v2.md`

**Estimated time**: 10–14 hours

---

## Scope — delta from V1 (already built in Phases 02–08)

| Area | V1 (done) | V2 (this phase) |
|---|---|---|
| Request schema (`sap-core::TranscriptionRequest`) | `num_speakers: Option<u32>`, `keyterms: Option<Vec<String>>` | `num_speakers: {min,max}`, `keyterms: (string \| {keys})[]`, add `prompt`, `find_replace`, `mode`, `filter_filler_words`, `speaker_labels`, `replace_labels_in_transcript`, `channel_speakers` |
| Response schema (`sap-core::Segment`) | `start/end/speaker/language/text/confidence/…/hypotheses` | add `channel: Option<i32>`, `keyterms: Option<Vec<KeytermMatch>>` |
| Keyterms | plain `string[]` → `asr-primary` biasing | richer `(string \| {keys: string[]})[]`, plus prompt, find/replace, premade modes, output annotation (§12) |
| Speaker enrollment (`speaker-label-worker`) | embeddings only | add per-speaker **candidate names** list (§6a) for §13.2 name replacement |
| Diarization | single target count, single-channel | min/max range (§13.1), `speaker_labels` + name replacement (§13.2), multi-channel (§13.3) |
| Output quality | — | `filter_filler_words` (§14) |

Everything else in the pipeline (escalation gate, ROVER reconciliation, QA flagging, held-connection + webhook delivery, `GET /v1/transcriptions/{job_id}`, `max_http_wait_seconds`) is unchanged — reuse as-is.

---

## Architecture Flow (this phase)

```
gateway (extended request schema)
    → parse + validate new fields (§7)
    → store request JSON in job hash (already done by Phase 03/04)
    → enqueue q:preprocess   [UNCHANGED]

preprocess-worker (Phase 03)
    → NEW: detect channel count; split multi-channel audio into per-channel files
      (only when channel_speakers present or >1 channel detected — §13.3)

diarize-worker (Phase 05)
    → NEW: accept num_speakers {min,max} instead of single count → pass to
      diarization service clustering constraint (§13.1)
    → NEW: run per-channel diarization when channel files present (§13.3)

speaker-label-worker (Phase 08)
    → EXTEND: enrollment stores candidate_names[] (§6a)
    → EXTEND: apply speaker_labels override + in-transcript name replacement (§13.2)
    → EXTEND: per-channel labeling when channel_speakers present (§13.3)

finalize-worker (this phase — §12 + §14 post-processing)
    → reconcile → segments (existing)
    → NEW: keyterm/prompt/find-replace/mode merge + detection (§12)
    → NEW: in-transcript name replacement already applied upstream (§13.2)
    → NEW: filler-word filtration (§14, LAST step)
    → NEW: attach keyterms[] annotation per segment (§12.5)
    → assemble TranscriptResult (now with channel + keyterms fields)
    → publish completion + webhook   [UNCHANGED]
```

**Key ordering invariant** (§14): filler filtration runs **after** reconciliation, after keyterm/find-replace, and after name replacement — so filtering never interferes with detection matching against original wording. Keyterm/find-replace detection must run against the pre-filter text.

---

## Task Dependency Graph

```
T1 (schema: TranscriptionRequest + Segment types)  ────────────────┐
    ├──> T2  (prompt passthrough → asr-primary)                     │
    ├──> T3  (keyterms richer format → asr-primary biasing)         │
    ├──> T7  (min/max count → diarization)                          │
    └──> T8  (candidate names in enrollment)                        │
                                                                     │
T2,T3 ──> T4 (find/replace post-processing) ──> T5 (modes+merge)     │
            │                                                        │
            └──> T6 (output annotation keyterms[]) ──> T11 (filler)  │
                                                                     │
T8 ──> T9 (speaker_labels + name replacement)                        │
T7 ──> T10 (multi-channel diarization) ──> T12 (E2E)                 │
                                                     ▲               │
T4,T6,T9,T11 ────────────────────────────────────────┘               │
```

Wave 1 (parallel): T1, T7, T8 (all independent, blocked only on existing Phase 02/08 code).
Wave 2 (parallel): T2, T3, T10 (T2/T3 need T1 schema; T10 needs T7).
Wave 3: T4 (needs T2/T3), T9 (needs T8).
Wave 4: T5 (needs T4), T6 (needs T4), T11 (needs T4+T6).
Wave 5: T12 (needs everything).

---

## Detailed Tasks

### Task 1: Schema migration — extend `TranscriptionRequest` + `Segment` types

- **WHERE**: `crates/sap-core/src/types.rs`, `services/gateway/src/routes.rs`
- **HOW**:
  - Replace `num_speakers: Option<u32>` with `num_speakers: Option<SpeakerCountRange>` where `SpeakerCountRange { min: Option<u32>, max: Option<u32> }`. `min: None` → `0`, `max: None` → unbounded (§13.1).
  - Replace `keyterms: Option<Vec<String>>` with `keyterms: Option<Vec<KeytermEntry>>` where `KeytermEntry` is an untagged enum: `String` (plain) or `{ keys: Vec<String> }` (alternate-spelling group) (§12.2).
  - Add fields (all `#[serde(default)]`, `Option`): `prompt: Option<String>`, `find_replace: Option<Vec<FindReplaceEntry>>` (`{ key, value, replace, keys? }`), `mode: Option<String>`, `filter_filler_words: bool` (default `false`), `speaker_labels: Option<HashMap<String, String>>`, `replace_labels_in_transcript: bool` (default `true`), `channel_speakers: Option<Vec<ChannelSpeakers>>`.
  - Add `KeytermMatch { key: String, value: String, start_index: i32, end_index: i32, confidence: f64, replaced: bool }` (§12.5).
  - Add to `Segment`: `channel: Option<i32>` (default `None`), `keyterms: Option<Vec<KeytermMatch>>` (default `None`).
  - `gateway` route handler: parse/validate the new fields into the request JSON stored in the job hash (already the pattern from Phase 03/04). Reject invalid `mode` (unknown string), reject both-bounds-absent `num_speakers` as malformed only if an empty object is supplied.
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p sap-core` — roundtrip tests for new schema incl. `{keys}` grouping and `SpeakerCountRange`; `cargo test -p gateway` — new fields accepted and persisted into job hash request JSON.

### Task 2: Prompt passthrough → `asr-primary` context

- **WHERE**: `crates/sap-model/src/asr_primary.rs`, `services/transcribe-worker/src/handler.rs`
- **HOW** (§12.1): Thread `prompt` from the request into the `asr-primary` transcription call as scene-setting context. Reuse the existing context-biasing request path (already present for keyterms in Phase 02) — prompt is a sibling field, not a keyterm. Keep it small; no validation beyond length sanity. Feed only to `asr-primary` (the model that supports context biasing), never to `asr-secondary`/`asr-tertiary`.
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p sap-model` — prompt field serialized into `asr-primary` request payload; `cargo test -p transcribe-worker` — prompt flows from request JSON into model call.

### Task 3: Richer keyterms format → `asr-primary` context biasing

- **WHERE**: `crates/sap-model/src/asr_primary.rs`, `services/transcribe-worker/src/handler.rs`
- **HOW** (§12.2): Convert each `KeytermEntry` into the context-biasing hotword list. For a plain string, emit one biasing term (the correct spelling). For a `{ keys: [...] }` group, register all variant spellings biasing toward the single canonical output (the first element, or a canonical form carried alongside — decide and document: use the longest variant as canonical output, all variants as biasing inputs). No new model capability — just expand the existing keyterm input format.
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p sap-model` — group variants all map to one canonical biasing entry; `cargo test -p transcribe-worker` — grouped keyterms from request JSON reach the biasing call.

### Task 4: Find/replace post-processing (detection + optional rewrite)

- **WHERE**: `services/finalize-worker/src/find_replace.rs` (NEW), wire into `services/finalize-worker/src/handler.rs`
- **HOW** (§12.3): Post-processing pass over reconciled transcript text, independent of keyterms. For each `FindReplaceEntry` (supporting the same `{ keys: [...] }` alternate-spelling group): detect the term (`key` or any `keys` variant) as a literal/near-literal span in the segment text; if `replace: true`, rewrite that span to `value`; if `false`, leave text unchanged. Record every match (replaced or not) for §12.5 annotation with `start_index`/`end_index`. Runs on final text regardless of reconciliation path (confidence-select or ROVER). Uses the same span-detection helper as keyterm annotation (Task 6).
- **Category**: `unspecified-high` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p finalize-worker` — replace=true rewrites, replace=false annotates only, alternate-spelling group matches any variant, index offsets correct after multiple rewrites on one segment.

### Task 5: Premade modes + merge semantics

- **WHERE**: `services/finalize-worker/src/modes.rs` (NEW), static config bundles in `services/finalize-worker/modes/*.toml` (or embedded static data)
- **HOW** (§12.4): A `mode` string selects a premade bundle of `{ prompt, keyterms[], find_replace[] }` (placeholder content: `"pharmaceutical"`, `"legal"` with 2–3 trivial example terms each — real content is out of scope, the merge *mechanism* is in scope). Merge semantics (get exactly right):
  - **Prompt**: user `prompt`, if present, **fully replaces** the mode's prompt (not concatenated).
  - **Keyterms**: **union** with **exact-match-only dedup** (same string, or same `keys` group element-wise).
  - **Find/replace**: merge as a map keyed by `key` — **user entry completely overrides** the mode's entry for that key; mode-only keys pass through.
  - Unknown `mode` → validation error at request accept (Task 1).
- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p finalize-worker` — three-field merge matrix: prompt replace, keyterm dedup (exact vs near-duplicate), find/replace override-vs-passthrough, unknown-mode rejection.

### Task 6: Output annotation — `keyterms[]` per segment

- **WHERE**: `services/finalize-worker/src/annotate.rs` (NEW)
- **HOW** (§12.5): Emit a `keyterms` array per segment for every detected keyterm or find/replace match — `{ key, value, start_index, end_index, confidence, replaced }` — regardless of whether `replace` was `true`. Lets callers see what was detected even when text wasn't rewritten. Shared span-detection helper reused by Task 4. `confidence` = detection confidence (1.0 for exact literal match, lower for fuzzy/near match).
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p finalize-worker` — matches surfaced with correct indices both when replaced and not; empty array (or `null`) when no matches.

### Task 7: Min/max speaker-count range → diarization clustering

- **WHERE**: `services/diarize-worker/src/handler.rs`, `crates/sap-model/src/diarization.rs`
- **HOW** (§13.1): Replace single `num_speakers` count with `{ min, max }` bounds. `min: None` → `0`, `max: None` → unbounded (auto-detect upper). Pass both bounds through to the `diarization` service clustering, constraining rather than fixing the result. The count-only tier (§6, Phase 08) now reads this range instead of the old plain int; `num_speakers` range with no `speaker_source` still produces unlabeled `SPEAKER_00`-style clusters.
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p diarize-worker` — min-only, max-only, both, neither all clamp/auto-detect correctly; `cargo test -p diarization` — clustering accepts bounds, doesn't fix count.

### Task 8: Candidate names in speaker enrollment

- **WHERE**: `migrations/003_candidate_names.sql` (NEW), `services/speaker-label-worker/src/in_cluster.rs`
- **HOW** (§6a): Extend enrollment (Phase 08's `speaker_enrollments` table or a new join table `speaker_candidate_names(speaker_id, name, position)`) to store a **list of candidate names** per speaker (e.g. `["Dr. Smith", "Alex Smith"]`). Enrollment endpoint accepts the names list. `get_speaker_candidates` returns names alongside embeddings. This is what §13.2's in-transcript name replacement reads from; it's why only `in_cluster` can support name replacement (external_api/external_postgres have no name data).
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p speaker-label-worker` — enroll stores names, fetch returns them; migration applies cleanly.

### Task 9: `speaker_labels` override + in-transcript name replacement

- **WHERE**: `services/speaker-label-worker/src/handler.rs`, `services/speaker-label-worker/src/name_replace.rs` (NEW)
- **HOW** (§13.2, in_cluster only):
  - **`speaker_labels`**: `{ speaker_id: label }` overrides the resolved output `speaker.label` for that speaker (e.g. `"Clinician"`, `"Patient"`) — caller controls output vocabulary independent of stored names.
  - **`replace_labels_in_transcript`** (default `true`): when a speaker's stored candidate names (Task 8) are detected *spoken* in the transcript text (e.g. someone says "Thanks, Dr. Smith" and "Dr. Smith" is a candidate name), replace that in-text mention with the speaker's resolved label. Reuses the find/replace machinery (Task 4): candidate names become an auto-generated per-request find/replace list matched against the resolved `speaker_labels` value. `false` leaves spoken names untouched while labeling still happens.
  - Emit the replacement result down to finalize so `keyterms[]` annotation (§12.5) can surface it consistently if desired.
- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p speaker-label-worker` — label override wins; name-in-transcript replaced when `true`; untouched when `false`; near-literal span matching works per §12.3 machinery.

### Task 10: Multi-channel diarization

- **WHERE**: `services/preprocess-worker/src/handler.rs` (channel split), `services/diarize-worker/src/handler.rs` (per-channel), `services/align-merge-worker/src/merge.rs` (channel-tagged merge)
- **HOW** (§13.3): When input audio has multiple channels (detected at preprocess, or forced when `channel_speakers` present), split into per-channel audio files and diarize **each channel independently** — never merge channels into one pass. Each output `Segment` gets `channel: Option<i32>` (`null` single-channel). `channel_speakers: [{ speakers: [...], ... }, ...]` supplies per-channel speaker config mirroring `speaker_source`/`num_speakers`/`speaker_labels`; per-channel config takes precedence over top-level for covered channels; uncovered channels fall back to top-level or "none". Align/merge workers preserve channel identity through the pipeline.
- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p preprocess-worker` — stereo split into 2 channel files, mono stays 1; `cargo test -p diarize-worker` — independent diarization per channel; e2e — `channel` populated correctly, `channel_speakers` precedence honored.

### Task 11: Filler-word filtration

- **WHERE**: `services/finalize-worker/src/filler.rs` (NEW)
- **HOW** (§14): `filter_filler_words` (default `false`). When `true`, remove filler/disfluencies ("um", "uh", "like" as filler not comparison) from the final reconciled text. Runs **after** reconciliation and **after** keyterm/find-replace/name-replacement — never interferes with detection (which matched against original wording). Per-language filler lists preferred (English "um" vs Mandarin/Hindi equivalents); ship a config-driven per-language list with a conservative cross-lingual default for unlisted languages. This is a text rewrite on the *final* text only; annotation indices from Tasks 4/6 are computed on pre-filter text and must remain valid (or be recomputed against final text — decide and document; recompute is safer).
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p finalize-worker` — fillers removed when true, preserved when false, runs last (post find/replace), per-language list respected.

### Task 12: E2E tests

- **WHERE**: `tests/e2e/transcription_v2.rs` (NEW)
- **HOW** — scenarios covering the full delta:
  1. **Mode merge**: request with `mode="legal"` + user `prompt` + one user `keyterms` + one user `find_replace` → verify prompt replaced, keyterms deduped, user find/replace wins over mode entry.
  2. **Find/replace replace=false**: term detected, annotated in `keyterms[]`, text unchanged.
  3. **Find/replace replace=true**: text rewritten, annotation still present with `replaced: true`.
  4. **Min/max count**: `num_speakers={min:2}` → ≥2 clusters; `{max:3}` → ≤3 clusters; neither → auto.
  5. **speaker_labels + name replacement**: enroll speaker with candidate name "Dr. Smith", submit with `speaker_labels={"id":"Clinician"}`, transcript containing "Thanks, Dr. Smith" → `speaker.label="Clinician"`, in-text "Dr. Smith" → "Clinician".
  6. **Multi-channel**: stereo file with `channel_speakers` → per-channel segments with correct `channel` and independent speaker resolution.
  7. **Filler filter**: `filter_filler_words=true` removes "um"/"uh", `false` preserves.
  8. **Regression**: a plain V1 request (no new fields) still produces identical output shape (new fields default/`null`).
- **Category**: `deep` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test --test transcription_v2` all pass; full workspace `cargo test --workspace` green.

---

## Acceptance Criteria

- [ ] `TranscriptionRequest` accepts the full V2 schema; `num_speakers` is `{min,max}`, `keyterms` supports `{keys}` groups; new fields present with V1-safe defaults.
- [ ] `Segment` carries `channel` and `keyterms`; V1 consumers see `null`/`None` defaults (no regression).
- [ ] Prompt replaces mode prompt; keyterms union with exact-match dedup; find/replace map-keyed with user-override.
- [ ] Find/replace detection + rewrite correct; `keyterms[]` annotation emitted for both replace=true and replace=false.
- [ ] `num_speakers` min/max bounds constrain (not fix) diarization clustering; count-only tier reads the range.
- [ ] Candidate names stored at enrollment, fetched for matching, used for name replacement (in_cluster only).
- [ ] `speaker_labels` overrides resolved label; `replace_labels_in_transcript` (default true) rewrites spoken names to labels.
- [ ] Multi-channel audio diarized independently per channel; `channel` field populated; `channel_speakers` precedence honored.
- [ ] Filler filtration runs last, per-language lists, default off, never breaks keyterm indices.
- [ ] Unknown `mode` rejected at request accept.
- [ ] E2E suite (8 scenarios) green; full workspace green; clippy `-D warnings` clean.

## Commit Strategy

Branch: `phase-18-transcription-v2`

Atomic commits (order matters — each builds on prior):

1. `feat(sap-core): add V2 request/response schema (min/max count, keyterm groups, prompt, find/replace, mode, filler, speaker_labels, channel)` — types + gateway parsing/validation.
2. `feat(transcribe): thread prompt and grouped keyterms into asr-primary context biasing`
3. `feat(finalize): add find/replace post-processing with optional rewrite`
4. `feat(finalize): add premade modes with prompt/keyterm/find-replace merge semantics`
5. `feat(finalize): emit keyterms[] annotation per segment`
6. `feat(diarize): accept min/max speaker-count range in clustering`
7. `feat(speaker-label): store candidate names in enrollment`
8. `feat(speaker-label): speaker_labels override + in-transcript name replacement`
9. `feat(pipeline): multi-channel split + independent per-channel diarization`
10. `feat(finalize): filler-word filtration (runs last, per-language lists)`
11. `test(e2e): transcription V2 suite (8 scenarios)`
