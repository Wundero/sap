# Phase 24: Entity Detection & Sentiment Analysis (AssemblyAI parity — narrowed scope)

**Goal**: Add two classifier-style audio-intelligence outputs to the async pipeline: **entity detection** and **sentiment analysis**. Both are deterministic/model-based, built the same way as everything else in the pipeline — this deliberately respects the existing "no LLM-based post-processing" non-goal (`transcription-pipeline-prd.md` §2). They ride the finalized transcript (per-segment text) and annotate it, without touching transcription accuracy or reconciliation logic.

**PRD**: `prds/live-transcript-addendum-prd.md` §1 (extends `transcription-pipeline-prd.md` §1 goals).

**Dependencies**: Phase 03 (pipeline skeleton + shared volume + job hash), Phase 05–08 (finalized segments with stable `Segment` records), Phase 02 (model-serving service pattern — a new classifier service follows the same shape as `diarization`/`asr-secondary`).

**Estimated time**: 6–8 hours

---

## Scope — what's in, what's explicitly out

The addendum narrows AssemblyAI's full audio-intelligence suite to a concrete subset. This phase builds **only** the in-scope rows; the rest are documented here so they aren't accidentally built.

| Capability | Disposition | Why |
|---|---|---|
| **Entity detection** | **In scope — build** | classifier-style, deterministic/model-based |
| **Sentiment analysis** | **In scope — build** | classifier-style, deterministic/model-based |
| Topic detection | Deprioritized — do NOT build | better fit for a downstream webhook consumer to handle in post (generatively or otherwise) than for this pipeline to own |
| Content moderation | Deprioritized — do NOT build | same |
| PII redaction | Deprioritized — do NOT build | same |
| Profanity filtering | Deprioritized — do NOT build | same |
| Auto-chapters | Excluded — do NOT build | generative, conflicts with the existing classifier-vs-generative non-goal |
| Abstractive summarization | Excluded — do NOT build | generative, same |

The four "deprioritized" rows are not excluded for conflicting with any non-goal — they're a scope decision that a downstream consumer is the better owner. The two "excluded" rows are excluded per the same generative/classifier distinction Klarify itself already applies between transcription and its LLM note/summary layer.

---

## Architecture Flow (this phase)

Entity/sentiment operate on the finalized per-segment text, so they slot in as a new stage between `speaker-label-worker` and `finalize-worker` — a separate stage keeps the "one concern per stage" shape and avoids bloating finalize.

```
speaker-label-worker (Phase 08)
    → store labeled segments in job hash
    → enqueue q:analysis          (NEW queue)

analysis-worker (THIS PHASE, NEW):
    → consume q:analysis
    → per segment: read text (+ language from segment)
    → call nlp-classifier service (NER + sentiment)
    → annotate segments with entities[] + sentiment in job hash
    → enqueue q:finalize

finalize-worker (Phase 08 extension):
    → read entity + sentiment annotations from job hash
    → include entities[] + sentiment in TranscriptResult.segments[]
    → [INVARIANT] non-escalated segments still get annotations — classifiers run on
      ALL finalized segments, not just escalated ones (unlike QA scoring, which is
      escalation-only)
```

**Model-serving service (NEW)**: `nlp-classifier` — a Rust ONNX-Runtime service (same pattern as `diarization`/`asr-secondary`) exposing:
- `POST /ner` — `{ text, language }` → `{ entities: [ { text, label, start, end, confidence } ] }`
- `POST /sentiment` — `{ text, language }` → `{ label: "positive"|"negative"|"neutral", score: float }`

Both are text-in, structured-out — no audio, no streaming. This is a text model service, distinct from the audio model services, but deployed the same way (GPU optional, ONNX Runtime). Exact model choice (which NER / sentiment ONNX model) is an implementation detail to lock during Task 1 — see Assumptions.

---

## Task Dependency Graph

```
T1 (nlp-classifier model service) ──┐
                                     ├──> T3 (analysis-worker stage) ──> T4 (finalize schema) ──> T5 (E2E)
T2 (sap-core schema: Entity + Sentiment types) ──┘
```

T1 and T2 are parallelizable. T3 depends on T1 + T2. T4 depends on T3 (needs stored annotations). T5 is the final gate.

---

## Detailed Tasks

### Task 1: nlp-classifier model service (NER + sentiment)

- **WHERE**: `services/nlp-classifier/` (NEW — Cargo.toml, src/main.rs, src/handler.rs, Dockerfile, package.json)
- **HOW**:
  - Rust binary using `ort` (ONNX Runtime) to load a NER model and a sentiment model (paths from config, default `/models/ner/model.onnx`, `/models/sentiment/model.onnx`).
  - `POST /ner` and `POST /sentiment` with the JSON contracts above. `GET /health` for the standard healthcheck.
  - Tokenize input text, run the ONNX graph, decode to the structured response (label spans for NER; a softmax label + score for sentiment).
  - Language is accepted but treated as a hint — the model is multilingual or per-language; if the model can't handle a language, return a clear error rather than silently garbage (mirroring the existing "flag undecodable audio" pattern).
  - Model weights baked at build time (airgapped rule from `transcription-pipeline-prd.md` §3), never downloaded at container start.
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo build -p nlp-classifier`; unit test with a fixture text → correct entities/labels; `docker build` succeeds; `curl` smoke test on both endpoints.

### Task 2: sap-core schema — `Entity` + `Sentiment` types

- **WHERE**: `crates/sap-core/src/types.rs` (extend), `crates/sap-core/src/segment.rs` (or wherever `Segment` lives)
- **HOW**:
  - Add:
    ```rust
    pub struct Entity {
        pub text: String,
        pub label: String,        // "PERSON", "ORG", "LOCATION", "DATE", ...
        pub start: f64,           // char offset within the segment text
        pub end: f64,
        pub confidence: f32,
    }

    pub struct Sentiment {
        pub label: SentimentLabel, // Positive | Negative | Neutral
        pub score: f32,
    }
    ```
  - Add `entities: Vec<Entity>` and `sentiment: Option<Sentiment>` to the response `Segment` shape (all `Option`/default-empty so existing consumers and V1 fixtures stay deserializable — mirror the backward-compat approach used in Phase 19's event schema).
  - Public items get doc comments (`missing_docs = "warn"`).
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-core` — serde roundtrip of the extended `Segment`; V1-shaped `Segment` JSON still deserializes (empty entities / null sentiment).

### Task 3: analysis-worker stage

- **WHERE**: `services/analysis-worker/` (NEW), `crates/sap-queue/src/lib.rs` (add `q:analysis` constant + `AnalysisMessage`)
- **HOW**:
  - Consume `q:analysis`. For each segment, call `nlp-classifier` `POST /ner` + `POST /sentiment` (tokio::join — independent), store annotations in the job hash keyed per segment.
  - Fan-in not needed (single producer `speaker-label-worker` → single consumer `analysis-worker` → `finalize-worker`), but keep the same idempotency guard pattern (`analysis_done` HSETNX) as every other stage for crash-safety consistency with Phase 04.
  - On classifier error/timeout: annotate the segment with empty entities + null sentiment and log a warning — do NOT fail the whole job. Classifier output is additive; a transient classifier failure must not block transcript delivery (consistent with "webhook must always receive a polished transcript" priority from addendum §3).
  - Config: `nlp_classifier.base_url`, per-call timeout.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p analysis-worker` — enqueue/consume roundtrip, annotation storage, classifier-error degradation path.

### Task 4: finalize-worker schema integration

- **WHERE**: `services/finalize-worker/src/handler.rs` (extend)
- **HOW**: Read `entities` + `sentiment` from the job hash and emit them on `TranscriptResult.segments[]`. Preserve the invariant that transcription, escalation, QA, and speaker fields are byte-for-byte unchanged — this phase only *adds* fields. Non-escalated and escalated segments alike get annotations.
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo test -p finalize-worker` — final result includes `entities` + `sentiment`; existing fields unchanged; segments with classifier failure have empty/null annotations.

### Task 5: E2E test

- **WHERE**: `tests/e2e/entity_sentiment.rs` (NEW)
- **HOW** — scenarios:
  1. **Entity detection** — submit audio containing a known name/organization → result segments carry `entities` with correct `label` + `text`.
  2. **Sentiment** — submit audio with clearly positive/negative tone → `sentiment.label` matches expectation.
  3. **Classifier degradation** — stop `nlp-classifier` → job still completes, transcript delivered, `entities` empty / `sentiment` null, no job failure.
  4. **Non-escalated segments annotated** — a fully clean (non-escalated) job still gets entity/sentiment annotations.
  5. **Backward-compat** — a V1-shaped response expectation (no entity/sentiment fields) still validates against a client that ignores the new fields.
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test entity_sentiment` — all 5 scenarios pass.

---

## Acceptance Criteria

- [ ] `nlp-classifier` service exposes `/ner` + `/sentiment` + `/health`, model weights baked at build time (airgapped).
- [ ] `analysis-worker` runs between `speaker-label-worker` and `finalize-worker`, consuming `q:analysis`.
- [ ] `TranscriptResult.segments[]` gains `entities` + `sentiment`; all pre-existing fields unchanged.
- [ ] Classifiers run on ALL finalized segments (not just escalated ones).
- [ ] Classifier failure/timeout degrades gracefully — transcript still delivered, annotations empty/null.
- [ ] Topic detection, content moderation, PII redaction, profanity filtering, auto-chapters, and abstractive summarization are NOT built (explicitly out of scope).
- [ ] Backward-compatible: existing consumers and V1 fixtures remain deserializable.
- [ ] E2E suite (5 scenarios) green; clippy `-D warnings` clean.

## Commit Strategy

Branch: `phase-24-entity-sentiment`

Atomic commits:

1. `feat(sap-core): add Entity and Sentiment types + Segment fields`
2. `feat(nlp-classifier): add ONNX Runtime NER + sentiment model service`
3. `feat(analysis-worker): add classifier stage consuming q:analysis`
4. `feat(finalize-worker): emit entities + sentiment in TranscriptResult`
5. `test(e2e): add entity/sentiment integration suite`

## Assumptions (flag back if wrong)

- Exact NER/sentiment ONNX model choice is unconfirmed — pick during Task 1 from available airgapped-compatible models, and flag the choice. The plan commits to the *interface* (`/ner`, `/sentiment` contracts) and the *placement* (new stage + new service), not to a specific model family.
- A single `nlp-classifier` service hosting both models is sufficient at this scale; if NER and sentiment have very different compute footprints, splitting into two services is a trivial follow-up, not a rework.
- Entity/sentiment annotations are best-effort additive output — a classifier failure never blocks the held-connection response or the webhook.
