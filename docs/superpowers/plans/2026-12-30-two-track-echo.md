# Two-Track Echo Removal Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** When a caller explicitly declares a `local`/`remote` track relationship, remove the remote speaker's echo from the local track after post-transcription while keeping uncertain words and preserving review access.

**Architecture:** Track relationships are stored on the session and exposed through recording/session APIs and both SDKs. When both declared tracks have current final transcripts, the store schedules a `track_echo` worker job (recordings only, no extra quota/usage). The worker decodes both tracks, aligns their loudness envelopes with a bounded delay, requires both audio evidence (delayed, lower-level, mostly explained by remote) and transcript text similarity, marks only local utterances with structured echo evidence, updates the stored transcript in place, and emits a filtered default transcript event. API responses filter marked utterances by default and expose them with `?include_echo=true`. No relationship, one track, or stereo-room recordings schedule nothing.

**Tech Stack:** Rust (axum, utoipa, sqlx/Postgres, sap-domain/sap-processing/sap-store/sap-worker/sap-server), TypeScript/Bun SDKs generated from OpenAPI.

**Spec:** Issue #178 (`gh issue view 178 --repo Wundero/sap`).

## Global Constraints

- Never infer track roles; only an explicit caller-declared `track_relationships` entry enables processing.
- Keep words when unsure; require both audio and text evidence, defaulting to conservative thresholds.
- Mark echo utterances in place with a reason; never delete words. Default transcript excludes marked utterances; `include_echo=true` exposes them for review.
- No behavior change for one-track recordings, undeclared relationships, or stereo-room single-room recordings.
- Post-transcription only for recording final transcripts; live provisional/streaming echo is deferred and documented.
- Preserve speaker matching fields and processed-audio/quota usage; echo post-processing is not separately billed.
- Measurements and threshold weights are manual; no cloud calls or new datasets.
- Do not run workspace-wide `cargo fmt --check`; format/test/clippy touched packages with `-D warnings`.

## Review Focus

- Caller declares local/remote but one side is missing or only one track uploaded: no echo job and no mutation.
- Local utterance is a short reply like "yeah" while both people speak: audio level/residual evidence must keep it unless it is clearly quieter and explained by delayed remote audio.
- Person repeats the other's words or both talk at once: high text similarity alone must never remove words; local speech energy must reject it.
- Speaker fields on marked utterances remain available for review, and kept utterances retain speaker assignments; quota/usage rows do not double count.
- Retry/re-transcription after echo: old echo marks must not leak, and a fresh echo pass is scheduled only when both current part jobs have final transcripts.

---

### Task 1: Domain track relationships and echo metadata

**Files:**
- Modify: `crates/sap-domain/src/recording.rs`, `crates/sap-domain/src/transcript.rs`, `crates/sap-domain/src/lib.rs`
- Test: unit tests in `crates/sap-domain/src/recording.rs`, `crates/sap-domain/src/transcript.rs`

**Interfaces:**
- `TrackRef { stream_id: u16, channel_index: u16 }` (Copy, Serialize, Deserialize, ToSchema)
- `TrackRelationship { local: TrackRef, remote: TrackRef }` (Serialize, Deserialize, ToSchema)
- `MAX_TRACK_RELATIONSHIPS: usize = 8`, `validate_track_relationships(&[TrackRelationship]) -> Result<(), String>`
- `Utterance.echo: Option<EchoInfo>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`
- `EchoInfo { reason: String, delay_ms: i64, level_db: f32, residual_ratio: f32, text_similarity: f32 }`
- `Transcript::view(&self, include_echo: bool) -> Transcript` / `retain_non_echo` helper.

- [ ] Write failing domain tests: valid disjoint relationship passes; same local/remote track, duplicate track, or >8 relationships fail; legacy utterance JSON defaults `echo: None`; `view(false)` removes only marked utterances and `view(true)` keeps them with reason/evidence.
- [ ] Run `cargo test -p sap-domain` and confirm failures.
- [ ] Implement types, validation, `Transcript::view`, and update every `Utterance` literal in the workspace with `echo: None` (or the test fixture value).
- [ ] Run `cargo test -p sap-domain` and confirm pass; commit `feat(domain): declare track relationships and echo metadata`.

### Task 2: Echo detection post-processor

**Files:**
- Create: `crates/sap-processing/src/echo.rs`
- Modify: `crates/sap-processing/src/lib.rs` (export module/types)
- Test: `#[cfg(test)]` in `echo.rs` plus `crates/sap-processing/tests/echo_scenarios.rs` (or unit module) for measurement.

**Interfaces:**
- `EchoConfig { max_delay_ms: u64, max_level_db: f32, max_residual_ratio: f32, min_text_similarity: f32, text_window_ms: u64 }` with `Default` (500, -10.0, 0.25, 0.8, 1000) and `validate() -> Result<(), String>`.
- `EchoReport { marked_utterances: usize, marked_words: usize }`
- `mark_echo_utterances(local: &mut Transcript, remote: &Transcript, local_pcm: &[i16], remote_pcm: &[i16], config: &EchoConfig) -> EchoReport`
- `echo_signature` helpers private: 20 ms RMS frames, per-utterance delay search `0..=max_delay_ms`, least-squares gain/residual + level dB, token LCS similarity over remote utterances overlapping with `text_window_ms`.

- [ ] Write failing processing tests with synthetic 16 kHz PCM and transcripts for: speakers echo marked; headphones matching words kept; both talking at once kept; short echo reply marked; ambiguous short "yeah" kept; one person repeating the other's words kept; config invalid values rejected.
- [ ] Add measurement test with ground-truth echo markers computing `false_removed_words` and `missed_echo_words`, asserting no wrong removals in the default suite and `false_removed_words <= missed_echo_words` (default favours keeping words).
- [ ] Run targeted `cargo test -p sap-processing echo` and confirm failure.
- [ ] Implement `echo.rs` and exports; confirm targeted tests pass; run `cargo test -p sap-processing` and `cargo clippy -p sap-processing --all-targets -- -D warnings`.
- [ ] Commit `feat(processing): detect delayed track echo using audio and text evidence`.

### Task 3: Persistence, scheduling, echo worker, and quota preservation

**Files:**
- Create: `crates/sap-store/migrations/0036_track_echo.sql`
- Modify: `crates/sap-domain/src/lib.rs` (`WorkKind::TrackEcho` + parse), `crates/sap-store/src/lib.rs`, `crates/sap-store/src/recordings.rs`, `crates/sap-store/src/quota` if needed, `services/sap/src/worker.rs`, `services/sap/src/config.rs`, `services/sap/src/main.rs`
- Test: DB tests in `crates/sap-store/src/lib.rs` and worker tests in `services/sap/src/worker.rs`.

**Interfaces:**
- Migration adds `sessions.track_relationships jsonb NOT NULL DEFAULT '[]'::jsonb`.
- `SessionRecord.track_relationships: Vec<TrackRelationship>`; `create_session_tx(..., track_relationships: &[TrackRelationship])`; `Store::create_session_with_relationships`.
- `Store::complete_transcription_with_quota` calls `schedule_track_echo_if_ready_tx`: only when session has a recording, both tracks in each relationship have current `session_jobs` job succeeded with final transcript, and no active `track_echo` work for that pair; inserts a queued job (`audio_id NULL`) + pending `track_echo` work item with input `{session_id, relationship}`; no quota reservation.
- `Store::get_session_track_final_transcript`, `session_track_audio`, `apply_track_echo(claim, track, transcript)` (lease-fenced update of final transcript, job completion/webhook, filtered recording event, status event).
- `worker::TrackEchoHandler` / `run_track_echo` loads both audio objects, decodes with `decode_pcm16k`, runs `mark_echo_utterances`, applies update. Main spawns it per worker concurrency. Config env/file thresholds under `[worker]`: `echo_max_delay_ms`, `echo_max_level_db`, `echo_max_residual_ratio`, `echo_min_text_similarity`, `echo_text_window_ms` and `SAP_ECHO_*` equivalents.
- Recording status snapshot/event stays `processing` while a `track_echo` work item is pending/leased.

- [ ] Write failing store tests: relationships round-trip; single-track/no-relationship/no-recording schedules no track_echo; two ready tracks schedule exactly one echo job with no quota reservation; retry cancels stale scheduling until both current jobs are final.
- [ ] Write failing worker test: synthetic speakers echo audio + transcripts with speaker metadata, run echo handler via `run_once`, assert local echo utterance marked with reason, remote unchanged, speakers preserved, transcript event/status updated, processed-audio usage unchanged, no extra reservation.
- [ ] Run tests (DB available via compose `postgres`) and confirm failures.
- [ ] Implement migration/store/worker/config and make tests pass; run `cargo test -p sap-store -p sap-domain`, `cargo test -p sap-server worker` (or targeted), `cargo clippy -p sap-store -p sap-server --all-targets -- -D warnings`.
- [ ] Commit `feat(store): schedule and apply post-transcription track echo`.

### Task 4: API/OpenAPI and client review access

**Files:**
- Modify: `services/sap/src/recordings.rs`, `services/sap/src/session.rs`, `services/sap/src/wire.rs`, `services/sap/src/openapi.rs`
- Test: `services/sap/tests/recordings.rs` add API tests.

**Interfaces:**
- `CreateRecording` and `CreateSession` accept `track_relationships: Vec<TrackRelationship>` (default empty, reject invalid with 400 generic message); created/snapshot/session responses include `track_relationships`; invalid track relationships return 400 before creating anything.
- `GET /v1/recordings/{id}/transcript` and `GET /v1/sessions/{id}/transcript` accept `include_echo` (bool, default false); `snapshot` filters echo utterances by default; revisions query also accepts `include_echo`; default events/snapshot exclude echo utterances while stored transcript keeps all.
- OpenAPI schemas include `TrackRef`, `TrackRelationship`, `EchoInfo`, `Utterance.echo`, updated CreateRecording/CreateSession/Recording/Session.

- [ ] Write failing API tests: create recording with relationship returns it; invalid/duplicate/self relationships return 400; snapshot default hides marked echo utterance while `?include_echo=true` shows it with reason and preserved speaker; no-relationship/single-track responses unchanged.
- [ ] Run targeted `cargo test -p sap-server --test recordings` and confirm failure.
- [ ] Implement API filtering/query wiring/response fields and validation; make tests pass; run `cargo test -p sap-server --test recordings --test openapi_routes` and clippy.
- [ ] Commit `feat(api): expose declared track relationships and echo review`.

### Task 5: Both SDKs

**Files:**
- Modify: `packages/sap-server-sdk/openapi/public.json`, generated `packages/sap-server-sdk/src/{api-types,zod,generated}.ts`, `packages/sap-server-sdk/src/{types,index}.ts`
- Modify: `packages/sap-client-sdk/src/{api-types,zod,recordings,transcript,live}.ts`
- Test: `packages/sap-server-sdk/tests/*.test.ts`, `packages/sap-client-sdk/tests/recordings-client.test.ts`, `transcript.test.ts`

**Interfaces:**
- Regenerate OpenAPI snapshot via `bun run generate:openapi` in server SDK then `bun run generate:sdk`; regenerate client API/zod.
- Server SDK exports `TrackRef`, `TrackRelationship`, `EchoInfo`; `CreateRecordingInput`/`CreateSessionInput` accept `track_relationships?: TrackRelationship[] | null`; `TranscriptUtterance.echo?: EchoInfo | null`; `recordings.transcript(id, options?, request?)` and `sessions.transcript` support `includeEcho`; wrappers send `include_echo=true`.
- Client SDK exports relationship/echo types from generated schema; `RecordingsClient.create` uses schema; add `track_relationships` to `RecordingUploadOptions`, `LiveRecordingOptions`, `transcript(id, {includeEcho})`; transcript TypeScript type includes `echo?: EchoInfo | null`.

- [ ] Write failing SDK tests: creating recording/session sends `track_relationships`; transcript review call sends `include_echo=true`; both SDKs keep existing calls working without the new field.
- [ ] Regenerate artifacts, update wrappers/types, run `bun test` in both packages, `bun run typecheck`, `bun run lint`.
- [ ] Commit `feat(sdk): declare track relationships and echo review queries`.

### Task 6: Docs and discovery

**Files:**
- Modify: `docs/transcripts.md`, `docs/sessions.md`, `docs/platform-configuration.md`
- Create: `docs/discoveries/2026-12-30-two-track-echo.md`

- [ ] Document `track_relationships` schema/validation, conservative defaults/thresholds/env vars, review `include_echo`, no-op cases, speaker/usage preservation, manual measurement results/default tradeoff, and explicitly note live provisional echo is deferred (post-transcription recordings only).
- [ ] Record non-obvious findings/manual calibration notes in the new discovery file.
- [ ] Run formatting/tests/clippy for touched Rust packages and SDK tests/typecheck/lint; commit `docs: document two-track echo post-processing`.

### Manual items

- Real speakers/headphones recordings on actual hardware still need subjective tuning; defaults are conservative and manually chosen, no cloud dataset used.
- Live streaming/provisional echo is intentionally deferred.
