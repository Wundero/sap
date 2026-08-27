# Phase 25: Offline-Quality Progressive Delivery (addendum §3, §2, §5)

**Goal**: Add a second live-transcription mode, distinct from `live-transcription-prd.md`'s fast/fallback tiers (§4.2) and rolling correction (§12). When enabled, each completed turn's *authoritative* result is the full async pipeline's output for that turn's audio — streamed back to the client as a `correction` event — while the webhook-delivered transcript stays the full-session async pipeline output. This phase also bundles the two session-state mechanisms that exist to make that mode (and the eventual whole-session pass) faster and cheaper: **mid-session enrollment self-update** (§2) and **in-session incremental diarization state** (§5).

**PRD**: `prds/live-transcript-addendum-prd.md` §2, §3, §5. (Section 4 — the per-turn-vs-whole-session priority resolution — is folded into the delivery semantics below; it does not introduce new machinery.)

**Dependencies**: Phase 12 (session lifecycle + dual-tee recording), Phase 13 (turn detection + `turn_end` events), Phase 14 (`submit-for-processing` + `awaiting_close_and_process` state machine + job-id pre-allocation), Phase 15 (rolling correction — for the `correction` event type and stable per-word refs it reuses), Phase 08 (speaker-labeling §6a enrollment self-update — the post-session baseline §2 extends), Phase 19 (multi-stream — turn/diarization state is per-`(stream_id, channel)`).

**Estimated time**: 10–14 hours

---

## The core idea (addendum §3)

Rolling correction (Phase 15) upgrades fast-tier text using `asr-primary` alone — a real improvement, but short of the async pipeline's full treatment (escalation/ROVER, diarization, keyterm/find-replace, speaker labeling). This mode goes further: each segment's authoritative result is the **full async pipeline's output** for that turn's audio, not a lighter two-hypothesis correction. The fast tier's only job here is to give the client something to render immediately — every segment is expected to be superseded by its async-pipeline-quality version shortly after.

**The mode's actual point is that background processing and webhooks stay unchanged.** The session's full recording still gets whole-session async treatment once eligible, and the webhook-delivered transcript is always the full-session async pipeline's output *in full* — never an accumulation of live-tier or per-turn-corrected segments. Per-turn `correction` delivery is a presentation-layer nicety, genuinely nice to have but not required to be perfect, and completely decoupled from what backs the webhook.

---

## Scope — delta from the existing live modes

| Area | Rolling correction (Phase 15, built) | Progressive delivery (this phase) |
|---|---|---|
| Trigger | per-session `rolling_correction` config (window/turn-count) | per-session `progressive_offline_quality: true` flag |
| Mutual exclusivity | can't enable both — see session-creation validation | same |
| Per-turn target | `asr-primary` re-decode of the turn window | full async pipeline output for the turn's audio (escalation/ROVER, diarization, keyterms, speaker labeling) |
| Delivery to client | `correction` event with diff spans | **same** `correction` event type + stable per-word refs — looks like a correction that always arrives and always represents final quality |
| Background job / webhook | unchanged (`submit-for-processing` gated) | unchanged — full-session async pass still runs; webhook always full-session output |
| Diarization on per-turn delivery | n/a (rolling correction has no diarization) | provisional, turn-only-context diarization allowed — silently superseded by whole-session pass (§4) |

---

## Architecture Flow (this phase)

```
POST /v1/live-sessions
  json: { progressive_offline_quality: true, rolling_correction: null }   # mutually exclusive
    → session config stored in Redis (Phase 12)

live-gateway (Phase 13 session):
    → VAD turn_end fires for a turn
    → if progressive_offline_quality: submit that turn's audio to the async pipeline
      continuously — NOT gated behind submit-for-processing, NOT batched until close
    → per-turn trigger ≈ a rolling-correction window, but the target is the full
      transcription-pipeline-prd.md pipeline output for that turn's audio

async pipeline (Phases 03–08 + 18 + 24):
    → turn audio → preprocess → diarize+transcribe → align-merge → escalate/ROVER
      → speaker-label → analysis (Phase 24) → finalize → per-turn result

per-turn result streams back to client:
    → as a { "type": "correction", spans/segments: [...] } event (reusing Phase 15's
      event type + stable per-word references) — from the client's view it's just a
      correction that always arrives and always represents final quality

whole-session pass (UNCHANGED — the actual point):
    → session still eligible for submit-for-processing-equivalent treatment as a whole
    → webhook-delivered transcript = full-session async pipeline output, in full
    → per-turn delivery is presentation-layer only; NEVER the source of truth for the
      final result (addendum §3, §4)
```

**§2 — mid-session enrollment self-update (folds in here):** the same §6a self-updating enrollment loop from Phase 08, but it fires *during* a long-running session (for known/enrolled speakers) rather than only after job completion. A speaker matched from a thin enrollment sample early in a session gets sharper matching for the rest of that same session. Distinct risk vs. the post-session version: an early wrong match that clears the confidence floor can pull later correct matches toward the wrong speaker, compounding within one session in real time. Treat with more caution than baseline — the 0.95 floor is a *starting point*, not a settled answer; require a stricter floor and/or an additional guard before mid-session write-back (see Task 3).

**§5 — in-session incremental diarization state (folds in here):** maintain a running embedding set per in-session speaker cluster (known or unknown) that accumulates across the session, rather than each progressive-delivery window clustering from nothing. Later audio sharpens earlier assignments instead of each window being independently committed. Purpose is a cheaper/better final whole-session pass, not client polish. Same feedback-loop caution as §2: a confidence floor before a segment's embedding is folded into a cluster's running state — never automatic inclusion of everything assigned.

**§2 vs §5 distinction (do not conflate):** §2 updates *cross-session* enrollment data (touches the enrollment store); §5 is *in-session-only* clustering state that never touches the enrollment store. A session can use either, both, or neither. Both are instances of the per-session-state placement problem the homogeneous runtime PRD addresses — that PRD is the authoritative answer to *where* the state lives; this phase specifies *what* state exists.

---

## Task Dependency Graph

```
T1 (session flag progressive_offline_quality + mutual-exclusion validation) ──┐
T2 (per-turn progressive submit → async pipeline) ────────────────────────────┤
                                                                               ├──> T4 (correction-event delivery)
T3 (mid-session enrollment self-update, §2) ──────────────────────────────────┤
T5 (in-session incremental diarization state, §5) ────────────────────────────┤
                                                                               └──> T6 (E2E)
```

T1, T3, T5 are largely parallelizable. T2 depends on T1 (needs the flag to gate the trigger) and Phase 14's job-creation machinery. T4 depends on T2 (needs the per-turn async result to deliver). T5 feeds the whole-session pass and can proceed independently of T2/T4. T6 is the final gate.

---

## Detailed Tasks

### Task 1: Session flag + mutual-exclusion validation

- **WHERE**: `services/live-gateway/src/session.rs`, `services/live-gateway/src/routes.rs` (Phase 12 files)
- **HOW**: Add `progressive_offline_quality: bool` (default `false`) to `CreateSessionRequest` and `SessionRecord.config`. Validate at creation: `progressive_offline_quality == true && rolling_correction.enabled == true` → 400 (enabling both isn't coherent — one targets lighter correction, the other full replacement of the same segments). Persist the flag in the session's Redis config alongside the existing `rolling_correction` blob.
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo test -p live-gateway` — flag roundtrip; both-enabled → 400; flag alone → 201.

### Task 2: Per-turn progressive submit to the async pipeline

- **WHERE**: `services/live-gateway/src/progressive.rs` (NEW), `services/live-gateway/src/handoff.rs` (extend — reuse job creation from Phase 14)
- **HOW**: On each `turn_end` for a `progressive_offline_quality` session, enqueue that turn's audio (extracted from the dual-tee recording, same byte-offset approach as Phase 15 Task 2) into the async pipeline as a turn-scoped job. Reuse Phase 14's job-record creation and `q:preprocess` enqueue — but target the turn's audio span, not the whole recording. Each turn becomes eligible roughly the way a rolling-correction window does, but the target is the complete pipeline output for that turn's audio. Per-turn jobs are independent of the eventual whole-session job; they never replace or short-circuit it.
- **Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p live-gateway` — turn_end with flag → turn-scoped async job enqueued; turn_end without flag → no enqueue; whole-session `submit-for-processing` still works independently.

### Task 3: Mid-session enrollment self-update (§2)

- **WHERE**: `services/speaker-label-worker/src/in_cluster.rs` (extend — reuse §6a machinery), `crates/sap-core/src/enrollment.rs` (extend if needed)
- **HOW**: Implement the mid-session variant of the §6a self-update loop: for in-cluster matches on a live session's progressive-delivery turns, fire `q:enrollment-update` *during* the session (not gated on job completion). Reuse the same consumer from Phase 08 Task 3. Because of the compounding-wrong-match risk, apply stricter treatment than the post-session baseline: the 0.95 floor is the starting point, and this variant must additionally require the match to be stable across the accumulated enrollment (e.g. a stricter effective floor or a "must re-confirm after N more turns" guard) before write-back. Concrete threshold is an open question — see Open Questions.
- **Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p speaker-label-worker` — mid-session update fires for high-confidence stable matches; below-floor matches skipped; early wrong match does not compound (guard test).

### Task 4: Per-turn correction-event delivery

- **WHERE**: `services/live-gateway/src/event_relay.rs` (extend — Phase 13/15), `services/live-gateway/src/progressive.rs` (extend)
- **HOW**: Stream each turn's async-pipeline result back to the client as a `correction` event, reusing the exact event type and stable per-word references defined for rolling correction (Phase 15). From the client's perspective it's a correction that happens to always arrive and always represent final quality — no structurally different mechanism. Per-turn `correction` events **may** carry provisional, turn-only-context diarization (§4) — allowed to be rough; the whole-session pass silently supersedes it. Do NOT add complexity trying to make per-turn diarization "as good as possible."
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p live-gateway` — turn async result → `correction` event delivered with correct spans/segments; per-turn result never mutates the session's webhook-bound full recording.

### Task 5: In-session incremental diarization state (§5)

- **WHERE**: `services/live-gateway/src/diarization_state.rs` (NEW), or per-session Redis keys
- **HOW**: Maintain a cumulative, running embedding set per in-session speaker cluster (known or unknown) that accumulates across the session — not per-window-isolated clustering. Later audio sharpens earlier assignments. Expose this accumulated state for the whole-session pass (Phase 14/18) to consume, so it clusters the session's tail from accumulated evidence rather than from zero. Apply a confidence floor before a segment's embedding is folded into a cluster's running state (never auto-include everything assigned). This is in-session-only state — it must never touch the enrollment store (§2 is the cross-session mechanism; these are distinct).
- **Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p live-gateway` — embedding sets accumulate across windows; below-floor segment not folded; whole-session pass consumes accumulated state.

### Task 6: E2E test

- **WHERE**: `tests/e2e/progressive_delivery.rs` (NEW)
- **HOW** — scenarios:
  1. **Flag + mutual exclusivity** — create session with both flags → 400; with `progressive_offline_quality` alone → 201.
  2. **Per-turn authoritative correction** — stream audio, mock async pipeline to return a full-pipeline result for a turn → client receives a `correction` event carrying the async-pipeline-quality result.
  3. **Webhook stays full-session** — after session close, webhook receives the full-session async output *in full* (not an accumulation of per-turn corrections).
  4. **Per-turn delivery is not the source of truth** — assert per-turn corrections never alter the webhook payload.
  5. **Provisional per-turn diarization superseded** — per-turn correction may carry turn-only diarization; whole-session result's diarization is authoritative.
  6. **Mid-session enrollment (§2)** — enrolled speaker matched early → sharper match later in the same session; below-floor no write-back.
  7. **Incremental diarization state (§5)** — accumulated clusters sharpen a later whole-session pass; below-floor embeddings not folded.
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test progressive_delivery` — all 7 scenarios pass.

---

## Acceptance Criteria

- [ ] `progressive_offline_quality: true` is mutually exclusive with `rolling_correction.enabled` — enabling both returns 400.
- [ ] Completed turns auto-submit to the async pipeline continuously (not gated behind `submit-for-processing`, not batched until close).
- [ ] Each turn's authoritative result is the full async pipeline output (escalation/ROVER, diarization, keyterms, speaker labeling) — not a lighter `asr-primary` re-decode.
- [ ] Per-turn async results stream back as `correction` events reusing the Phase 15 event type + stable per-word refs.
- [ ] The webhook-delivered transcript is always the full-session async pipeline output, in full — never an accumulation of live-tier or per-turn-corrected segments.
- [ ] Per-turn `correction` delivery is decoupled from the webhook; it is never the source of truth for the final result.
- [ ] Per-turn `correction` events may carry provisional, turn-only-context diarization; whole-session diarization/speaker-labeling is authoritative (§4).
- [ ] Mid-session enrollment self-update (§2) fires during a session for known/enrolled speakers, with stricter treatment than the post-session 0.95-floor baseline.
- [ ] In-session incremental diarization state (§5) accumulates per-cluster embeddings across windows, with a confidence floor before folding a segment in.
- [ ] §2 (cross-session enrollment) and §5 (in-session clustering) remain distinct — §5 never touches the enrollment store.
- [ ] E2E suite (7 scenarios) green; clippy `-D warnings` clean.

## Commit Strategy

Branch: `phase-25-progressive-delivery`

Atomic commits:

1. `feat(live-gateway): add progressive_offline_quality flag + rolling_correction mutual exclusion`
2. `feat(live-gateway): submit completed turns to async pipeline continuously when progressive mode enabled`
3. `feat(live-gateway): deliver per-turn async results as correction events`
4. `feat(speaker-label): add mid-session enrollment self-update with stricter floor guard`
5. `feat(live-gateway): add in-session incremental diarization state for whole-session pass`
6. `test(e2e): add progressive delivery suite (7 scenarios)`

## Open Questions (ask before deciding)

- **§2 mid-session confidence floor**: the addendum states the 0.95 floor is a *starting point, not a settled answer* for the mid-session variant specifically. What stricter effective floor / re-confirmation guard is acceptable before mid-session write-back? This needs an explicit answer before Task 3 is built, since the wrong default is a compounding-error risk within a single session.
- **Per-turn job fan-out cost**: submitting every turn as a full async-pipeline job multiplies pipeline load (escalation/ROVER per turn). Confirm the expected turn rate so the per-turn job can be sized (or confirm a turn-coalescing threshold is acceptable).
