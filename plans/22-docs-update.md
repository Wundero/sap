# Phase 22: Documentation Update — Match Implemented Behavior

**Goal**: Update and expand `docs/` (and `README.md`) to reflect the full implemented behavior of Phases 01–21 — including the transcription V2 features (Phase 18), live multi-stream/multi-channel (Phase 19), TTS streaming (Phase 20), and the voice agent (Phase 21) — replacing the placeholder stubs and the V1-era docs produced by Phase 11. To be written **after** all implementation phases are done, so every doc matches actual behavior, not plan intent.

**Dependencies**: Phases 01–21 implemented and verified. (This is the final documentation pass; it blocks on nothing downstream.)

**Estimated time**: 4–6 hours

---

## Scope

The `docs/` directory currently holds four placeholders (`architecture.md`, `api.md`, `deployment.md`, `development.md`) pointing at Phase 11, plus Phase 11 planned `runbook.md`, `live-architecture.md`, `live-api.md`. This phase:

1. Replaces placeholder content with up-to-date docs reflecting Phases 01–21.
2. Adds docs for the four new systems (transcription V2, live multi-stream, TTS, voice agent).
3. Updates `README.md` (currently a 6-byte stub) into a real project overview.
4. Ensures cross-references resolve (docs ↔ `plans/` ↔ `prds/`).

---

## Task Dependency Graph

```
T1 (README overview) ── (independent)
T2 (architecture.md)  ── (independent; reads from all implemented phases)
T3 (api.md)           ── (independent)
T4 (deployment.md)    ── (independent)
T5 (development.md)   ── (independent)
T6 (new: transcription-v2 + multi-stream docs)
T7 (new: voice-agent + tts docs)
T8 (runbook + cross-link consistency pass) ── (depends on T2–T7 for accurate links)
```

All of T1–T7 are parallelizable (different files, no write conflicts). T8 is a final pass.

---

## Detailed Tasks

### Task 1: `README.md` — real project overview

- **WHERE**: `README.md`
- **HOW**: Replace the stub. Cover: what the system is (self-hosted async transcription + live transcription + voice agent + TTS), the monorepo layout (crates/services/packages/prds/plans/docs), quick-start (Docker Compose up, run tests), link to each doc. Keep it a landing page, not exhaustive — defer detail to `docs/`.
- **Category**: `writing` | Skills: []
- **Verify**: README renders; links resolve to existing files.

### Task 2: `docs/architecture.md` — full architecture incl. new systems

- **WHERE**: `docs/architecture.md`
- **HOW**: Document the async pipeline (Phases 02–08) with the V2 additions (keyterms/prompt/find-replace/modes, diarization min/max + multi-channel, filler filter — Phase 18), the live system (Phases 12–17) with multi-stream/multi-channel (Phase 19), and the two new systems: TTS streaming (Phase 20) and the voice agent (Phase 21). Include the stage-worker chain diagram, the live dual-tee + `(stream_id, channel_index)` model, and the conversation → live-session + TTS relationship. Update the service inventory table with `tts-gateway`, `tts-primary`, `tts-fallback`, `voice-agent-gateway`.
- **Category**: `writing` | Skills: []
- **Verify**: every service in `services/` appears in the inventory; diagrams match Phase 12–21 plan flows.

### Task 3: `docs/api.md` — API reference incl. new endpoints

- **WHERE**: `docs/api.md`
- **HOW**: Full API reference covering:
  - Async: `POST /v1/transcriptions` with the **V2** request schema (min/max `num_speakers`, `prompt`, grouped `keyterms`, `find_replace`, `mode`, `filter_filler_words`, `speaker_labels`, `replace_labels_in_transcript`, `channel_speakers`) and V2 response schema (`channel`, `keyterms[]`). `GET /v1/transcriptions/{job_id}`.
  - Live: `POST /v1/live-sessions`, WebSocket stream (all event types incl. `stream_ack` + `stream_id`/`channel` attribution), `submit-for-processing`, `POST /v1/auth/refresh`.
  - TTS: `POST /v1/tts/stream`, `POST /v1/tts/stream/{id}/cancel`.
  - Voice agent: `POST /v1/conversations`, `client-stream`, `admin-stream` (event + command schema), `POST /v1/conversations/{id}/stop`.
  - Request/response examples for each.
- **Category**: `writing` | Skills: []
- **Verify**: every endpoint name matches the implemented route handlers (`grep route` across services); examples match the actual serde schema in `sap-core`/`sap-live-core`.

### Task 4: `docs/deployment.md` — services, config, scaling

- **WHERE**: `docs/deployment.md`
- **HOW**: Update for the full service set (add `tts-primary`, `tts-fallback`, `tts-gateway`, `voice-agent-gateway`; note GPU scheduling via Swarm `generic_resources`). Document new mounted config surfaces: TTS `voices.toml`, voice-agent `barge_in.auto_cancel`, live `live.time_alignment`, `live.fast_languages`, `live.unclaimed_session_ttl_seconds`. Keep airgapped-build (Phase 10) and Compose/Swarm guidance current.
- **Category**: `writing` | Skills: []
- **Verify**: config keys match `sap-core::config` / service config structs; service list matches `services/` + `docker/`.

### Task 5: `docs/development.md` — local setup, testing, contribution

- **WHERE**: `docs/development.md`
- **HOW**: Update for the new crates/services and modules added in Phases 18–21 (e.g. `finalize-worker/src/{find_replace,modes,annotate,filler}.rs`, `speaker-label-worker/src/name_replace.rs`, `live-gateway` multi-stream, `tts-gateway`, `voice-agent-gateway`). Document test commands (per-crate, e2e suites incl. `transcription_v2`, `multi_stream`, `tts`, `voice_agent`), clippy/oxlint gates, and the `--test-threads=1` Redis isolation note (from DISCOVERIES).
- **Category**: `writing` | Skills: []
- **Verify**: commands actually run; module paths match the tree.

### Task 6: New docs — transcription V2 + live multi-stream

- **WHERE**: `docs/transcription-v2.md` (NEW), extend `docs/live-architecture.md` + `docs/live-api.md` (Phase 11) with multi-stream
- **HOW**: `transcription-v2.md` documents the V2 delta: keyterms/prompt/find-replace/mode merge semantics, min/max speaker count, `speaker_labels` + name replacement, multi-channel diarization, filler filtration — with the merge-semantics table spelled out (§12.4). Extend `live-architecture.md`/`live-api.md` for §4.4 multi-stream/multi-channel: `stream_id` assignment, per-`(stream,channel)` model, manifest recording, cross-stream time alignment, and the channel-index chunk-framing amendment.
- **Category**: `writing` | Skills: []
- **Verify**: merge-semantics table matches Phase 18 Task 5; multi-stream event schema matches `sap-live-core::events`.

### Task 7: New docs — voice agent + TTS

- **WHERE**: `docs/voice-agent.md` (NEW), `docs/tts.md` (NEW)
- **HOW**: `voice-agent.md`: conversation state machine, wake-phrase fuzzy matching, dual delivery (client/admin streams) with full event+command schema, barge-in + auto-cancel, turn-taking, end-of-thought modes. `tts.md`: language detection + override, tiered routing (primary/fallback + hard error), voice preset catalog, standalone vs conversation-attached delivery, cancellation, and the explicit no-voice-cloning boundary.
- **Category**: `writing` | Skills: []
- **Verify**: event/command names match `voice-agent-gateway`; TTS API matches Phase 20 handlers.

### Task 8: Runbook + cross-link consistency

- **WHERE**: `docs/runbook.md` (extend Phase 11), all docs
- **HOW**: Extend the operations runbook with new-system troubleshooting (TTS cancellation lag, voice-agent barge-in false positives, multi-stream alignment drift, session reaper monitoring). Final cross-link pass: every doc links to the right `prds/` file and `plans/` phase; every internal reference resolves. Note any doc-vs-behavior drift in `DISCOVERIES.md` rather than silently "fixing" docs to match intent.
- **Category**: `writing` | Skills: []
- **Verify**: `grep` all `](` links in `docs/` — none dangling; runbook sections cover each new service.

---

## Acceptance Criteria

- [ ] `README.md` is a real landing page with working links.
- [ ] `docs/architecture.md`, `api.md`, `deployment.md`, `development.md` are no longer placeholders and reflect Phases 01–21.
- [ ] New docs exist for transcription V2, live multi-stream, voice agent, and TTS.
- [ ] API reference includes every endpoint and matches implemented schema.
- [ ] Deployment/development docs list every service and every config key.
- [ ] Runbook covers new-system troubleshooting.
- [ ] No dangling cross-references across `docs/` ↔ `plans/` ↔ `prds/`.

## Commit Strategy

Branch: `phase-22-docs`

Atomic commits:

1. `docs: rewrite README into project overview`
2. `docs: update architecture doc for V2, multi-stream, voice agent, TTS`
3. `docs: update API reference with V2 + live + TTS + conversation endpoints`
4. `docs: update deployment and development guides`
5. `docs: add transcription-v2 and multi-stream documentation`
6. `docs: add voice-agent and TTS documentation`
7. `docs: extend runbook and resolve cross-links`
