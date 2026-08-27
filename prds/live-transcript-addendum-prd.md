# Live streaming quality & diarization improvements — addendum PRD

**`transcription-pipeline-prd.md` and `live-transcription-prd.md` are frozen** — work against
them has already begun, and neither should be edited further. This document captures
everything that would otherwise have been added to those two documents since that point, as a
standalone addendum layered on top of both. Only the homogeneous runtime PRD
(`homogeneous-audio-runtime-prd.md`) remains mutable. As with the other documents: every
"Requirement" is something to build, every "Assumption" is something to flag back if wrong,
and every "Open question" needs an answer before an irreversible choice.

Everything here composes with the frozen documents rather than modifying them — read this
alongside them, not as a replacement for any part of either.

## 1. AssemblyAI feature parity — narrowed scope

Extends `transcription-pipeline-prd.md` §1's goals. A subset of AssemblyAI's audio
intelligence suite is a system goal, not scoped to what Klarify currently uses:

- **In scope, classifier-style, no conflict with the "no LLM-based post-processing"
  non-goal**: entity detection and sentiment analysis. Both are deterministic/model-based,
  built the same way as everything else in the pipeline.
- **Explicitly deprioritized** — not excluded for conflicting with any non-goal, but because
  they're a better fit for a downstream webhook consumer to handle in post (generatively or
  otherwise) than for this pipeline to own: topic detection, content moderation, PII
  redaction, profanity filtering.
- **Excluded per the existing generative/non-goal distinction**, same as Klarify's own
  separation between transcription and its LLM-driven note/summary layer: auto-chapters,
  abstractive summarization.

## 2. Mid-session enrollment self-update

Extends `transcription-pipeline-prd.md` §6a's self-updating enrollment mechanism (which
currently only fires after a job completes, benefiting future sessions).

A mid-session variant, for use with §3's progressive-delivery mode: the same mechanism can
also fire *during* a long-running session rather than only after completion, so a speaker
matched from a thin enrollment sample early in a session gets sharper matching for the rest
of that same session, not just future ones.

This carries a real, distinct risk beyond the post-session version: an early wrong match that
happens to clear the confidence floor can pull later, actually-correct matches toward the
wrong speaker, compounding within one session in real time rather than mildly polluting a
future one where a human might notice. Treat this with more caution than the baseline
mechanism, not equal caution — the same 0.95 confidence floor from §6a is a starting point,
not a settled answer for this variant specifically.

## 3. Offline-quality progressive delivery mode

A second mode for `live-transcription-prd.md`, distinct from that document's fast/fallback
tiers (§4.2 there), for callers who want streamed presentation **without** accepting the fast
tier's accuracy ceiling. Klarify's transition path from its current offline-only pipeline
toward streaming is the motivating case, but this isn't Klarify-specific plumbing — it's a
general mode any caller can opt into.

**The distinction from that document's rolling correction (§12):** rolling correction
upgrades fast-tier text using `asr-primary` alone — a real improvement, but still short of
the async pipeline's full treatment (escalation/ROVER, diarization, keyterm/find-replace,
speaker labeling). This mode goes further: each segment's *authoritative* result is the full
async pipeline's output for that segment, not a lighter two-hypothesis correction. The fast
tier's role here is purely to give the client something to render immediately for
responsiveness — every segment is expected to be superseded by its async-pipeline-quality
version shortly after, not just occasionally corrected.

- **Enabling it**: a session-creation flag (e.g. `progressive_offline_quality: true`,
  mutually exclusive with `rolling_correction` — enabling both isn't a coherent combination,
  since one targets lighter correction and the other targets full replacement of the same
  segments).
- **Mechanism**: when enabled, completed turns are submitted to the async pipeline
  automatically and continuously — not gated behind an explicit `submit-for-processing` call,
  and not batched until session close. Each turn becomes eligible for full async processing
  (per that document's §4.3 turn-end trigger) roughly the way a rolling-correction window
  does, but the target is `transcription-pipeline-prd.md`'s complete pipeline output for that
  turn's audio, not just an `asr-primary` re-decode.
- **Delivery**: the async result for a turn streams back as a `correction` event (per that
  document's §7), reusing the same event type and stable per-word references already defined
  for rolling correction — from the client's perspective this looks like a correction that
  happens to always arrive and always represents final quality, not a structurally different
  mechanism.
- **Background processing and webhooks stay unchanged, and this is the actual point of the
  mode.** The session's full recording still gets `submit-for-processing`-equivalent
  treatment as a whole once the session is eligible. **The webhook-delivered transcript is
  always the full-session async pipeline's output, in full — never an accumulation of
  live-tier or per-turn-corrected segments.** Per-turn `correction` delivery to the client is
  a presentation-layer nicety for live editing — genuinely nice to have, not required to be
  perfect, and completely decoupled from what backs the webhook. The client doesn't need to
  see a polished transcript in real time; the webhook needs to receive one. Don't let the
  per-turn delivery mechanism become, even accidentally, the source of truth for the final
  result.

## 4. Per-turn delivery versus whole-session diarization context — resolved

Resolved by priority rather than left as a tradeoff: the webhook result is always the
full-session pipeline's output, so whole-session diarization/speaker-labeling context is
authoritative, full stop. Per-turn `correction` events sent to the client during an active
session **may carry provisional, turn-only-context diarization** that gets silently
superseded once the whole-session pass finishes — that's fine, since the client-facing stream
was never the quality bar to protect. Don't add complexity trying to make per-turn
diarization provisionally "as good as possible" — it's explicitly allowed to be rough, since
nothing downstream depends on it being otherwise.

## 5. In-session incremental diarization state

An addition to §3's progressive-delivery mode, motivated by the same priority established
there — the point is a faster/better final whole-session pass, not a nicer live client view,
which stays explicitly allowed to be rough per §4.

- **Cumulative, not per-window-isolated clustering.** Rather than each progressive-delivery
  window's diarization pass starting clustering from nothing, maintain a running embedding
  set per in-session speaker cluster (known or unknown) that accumulates across the session.
  Later audio should be able to sharpen earlier assignments as more evidence arrives, rather
  than each window being independently, permanently committed the moment it's processed.
- **Purpose: cheaper and better final pass, not client polish.** When the session closes and
  the authoritative whole-session pass runs (the one backing the webhook, per §3), it should
  be able to consume this accumulated state rather than clustering the entire session from
  zero. Don't build this to make the client's live view better — that's already established
  as not the bar that matters (§4).
- **Mid-session enrollment self-update** (§2) for known/enrolled speakers is a related but
  distinct mechanism — that one updates cross-session enrollment data using this session's
  audio; this section is about in-session-only clustering state that never touches the
  enrollment store. A session can use either, both, or neither.
- **Same feedback-loop caution as §2 applies here too**: an early, wrong cluster assignment
  that gets incorporated into that cluster's running embedding set can pull later, correct
  assignments toward it. Worth the same conservative treatment — a confidence floor before a
  segment's embedding is folded into a cluster's running state, not automatic inclusion of
  everything assigned to a cluster.

## 6. Connection to per-session state placement (homogeneous runtime)

Sections 2 and 5 above are both instances of a general problem addressed in
`homogeneous-audio-runtime-prd.md`'s session-affinity design: per-session state (model
KV-cache/hidden-state continuity, in-session diarization clustering, mid-session enrollment
updates) needs to either stay pinned to wherever it started or have an explicit migration
story if a session's work moves between nodes. That document's placement design is the
authoritative answer to *where* this state lives during a session; this document specifies
*what* state exists and *why* it's worth maintaining incrementally.