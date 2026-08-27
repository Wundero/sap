# Homogeneous Rust audio runtime — build spec

**This work belongs on a separate branch from `main`, and stays experimental until it's
genuinely ready to replace anything currently running.** Nothing in this document authorizes
touching the existing pipeline docs (`transcription-pipeline-prd.md`,
`live-transcription-prd.md`, `client-audio-sdk-prd.md`, `voice-agent-prd.md`,
`tts-streaming-prd.md`) or any production deployment until this system has been evaluated and
a deliberate decision is made to cut over. Treat those five documents as the *requirements
source* this system aims to eventually satisfy — don't duplicate their content here, reference
them. As with the other documents: every "Requirement" is something to build, every
"Assumption" is something to flag back if wrong, and every "Open question" needs an answer
before an irreversible choice.

## 1. What this is

A single, homogeneous Rust binary that:
- Hosts a **configurable catalog of models** (ASR, TTS, VAD, diarization) rather than
  prescribing specific ones — the models chosen in the other PRDs become defaults, not
  hardcoded requirements.
- Runs its own inference (Candle-based primarily) instead of depending on vLLM/vLLM-Omni as a
  separate Python process.
- Self-clusters across however many nodes an admin deploys it to — the same binary/image runs
  everywhere; peer connectivity runs over `iroh` (dial-by-public-key QUIC with NAT traversal
  and relay fallback), which works uniformly regardless of deployment topology rather than
  needing a different discovery mechanism per platform (§4.4). Model placement is dynamic and
  automatic, rebalancing based on each node's actual available hardware rather than static
  per-node configuration.
- Is minimal-FFI where practical (pure Rust preferred), and accepts FFI specifically to
  narrow, heavily-audited runtimes like ONNX Runtime where the pure-Rust alternative isn't
  yet production-grade — not FFI-averse on principle, FFI-averse where it adds risk without
  buying anything (§3).
- Exposes its own API/SDK rather than mimicking any existing provider's endpoint shapes —
  this system supports features (§6 of the other PRDs) that don't map onto standard specs
  anyway, so there's no parity target to preserve.

## 2. Goals

- Serve as the model-hosting engine for two concrete downstream uses:
  - **Samantha** (personal project) — an always-listening, wake-phrase-driven live agent,
    consuming this system the way `voice-agent-prd.md` describes.
  - **Klarify's transcription pipeline** — replacing three existing production services
    (§6) with this one, deployed on Klarify's HIPAA-certified AWS account, ideally ECS
    Fargate.
- A pluggable model registry: family/task/backend/weights-path selection, in the spirit of
  `audio.cpp`'s `--task`/`--family`/`--model`/`--backend` CLI shape, but as a Rust
  configuration surface rather than a CLI-first tool.
- Preserve the *tiering* decisions already made elsewhere (fast vs. fallback live models,
  primary/secondary/tertiary escalation, etc.) as architecture — what becomes configurable is
  **which model fills a given role**, not whether the roles exist. Don't let "pluggable
  models" dissolve into undifferentiated genericism.
- Genuine streaming, built as offline-style inference over small buffered chunks, carrying
  model state (KV-cache / hidden state) forward across chunks within a turn rather than
  independent per-chunk calls (§4.3) — plus the two things already flagged as needing real
  care: language detection and turn-spanning.
- A broad benchmark suite covering every capability this system exposes — not diarization
  alone. ASR (WER), diarization (DER), TTS (latency/quality), VAD, wake-phrase detection
  (precision/recall), keyterm/find-replace accuracy, turn detection, and streaming latency
  each need their own harness and their own metric; diarization's `DiarizationBackend`
  pattern (§3) is the template, not the whole scope. Test data acquisition for each capability
  is still outstanding and tracked separately — the suite's *structure* should exist and be
  pluggable per-capability before all the data exists to fill it.
- No voice cloning, no voice conversion — out of scope per earlier discussion.
- DSpark is explicitly **not** being pursued at this time (confirmed decision, not an open
  question) — it requires training a paired draft/target checkpoint that doesn't exist for
  these models, which is a separate ML project, not a systems integration task.

## 3. Runtime foundation

- **Candle** (Hugging Face's Rust ML framework) as the primary inference foundation —
  inference-first, removes Python from the serving path, loads safetensors/ggml/PyTorch
  formats, has llama.cpp-style quantization support.
- **`any_tts`** (Candle-based, trait-based pluggable TTS backend) as the concrete starting
  point for the TTS side — it already has native Candle implementations of
  Qwen3-TTS-12Hz-1.7B-CustomVoice and VoiceDesign, which is your existing primary TTS choice.
  Mirror its trait-based backend pattern for the model registry (§4.1) more broadly, not just
  for TTS.
- **VAD**: `earshot` as primary, per your explicit preference — already pure Rust, no
  tension with the FFI-minimization goal.
- **Diarization**: evaluate `pyannote-rs` (both the ONNX Runtime-backed original and the
  Burn-based pure-Rust fork — these are genuinely different projects, test both separately)
  against `speakrs` (ONNX Runtime/CoreML-backed, matches pyannote accuracy) using the common
  trait interface below, against your own test sets rather than published numbers alone:

  ```rust
  pub struct DiarizationSegment {
      pub start: f32,
      pub end: f32,
      pub speaker_id: String,
      pub embedding: Option<Vec<f32>>,
  }
  pub struct DiarizationConfig {
      pub min_speakers: Option<usize>,
      pub max_speakers: Option<usize>,
  }
  pub trait DiarizationBackend {
      fn diarize(&self, samples: &[f32], sample_rate: u32, config: &DiarizationConfig)
          -> Result<Vec<DiarizationSegment>, DiarizationError>;
  }
  ```

  Build a small DER-scoring harness that runs every registered `DiarizationBackend`
  implementation against a labeled test set and reports comparable numbers — this is the
  actual deliverable for "evaluate them both," not a one-off manual comparison.
- **FFI policy**: pure Rust preferred; FFI to ONNX Runtime specifically is acceptable where
  the pure-Rust alternative isn't yet production-grade (this is true for diarization today —
  see the Burn-based fork's accuracy problems, flagged as a real, verified issue, not a
  theoretical one). Don't bind to broader, less-audited C++ engines (this is the actual
  reason to avoid something like sherpa-onnx here, more than FFI as an absolute rule) — a
  narrow, heavily-used runtime like ONNX Runtime is a materially different risk profile than
  a whole bespoke inference engine.
- **ASR/TTS request-concurrency**: evaluate `vllm.rs` and `atoma-infer` (both Candle-based,
  both implement continuous-batching/paged-KV-cache-style serving) before assuming continuous
  batching needs to be built from scratch — this is the single hardest piece of what vLLM
  currently provides, and there's real prior art in Rust for it now.

## 4. Architecture

### 4.1 Model registry

A configuration-driven catalog: `{ role, family, backend, weights_path, ... }` — where `role`
is one of the tiers already established elsewhere (`asr-primary`, `asr-secondary`,
`tts-primary`, `tts-fallback`, `diarization`, etc.), `family` names the model architecture,
and `backend` selects which trait implementation runs it. The previously-chosen models
(Qwen3-ASR, Qwen3-TTS, Whisper, Parakeet-TDT, etc.) become the default catalog entries for
their respective roles — the registry makes them swappable, not undefined.

### 4.2 Pluggable backend traits per model class

Following §3's `DiarizationBackend` pattern, define equivalent traits for ASR and TTS
backends so a role's concrete implementation is swappable without touching call sites. This
is the mechanism that makes "configurable, not prescribed" real rather than aspirational.

### 4.3 Streaming as chunked offline inference with carried-forward state

The core strategy: buffer audio to small chunks and run offline-style inference per chunk —
this is broadly correct and much simpler than building a from-scratch incremental decoder.
Three things need deliberate handling on top of that, not just chunk-size tuning — and the
first one has real, well-documented prior art worth studying directly rather than designing
from assumptions alone:

- **Cross-chunk model state continuity — study vLLM's chunked prefill, not just the concept
  of it.** vLLM doesn't treat a long input as independent pieces reprocessed from scratch —
  it splits a long prefill into chunks and interleaves them with ongoing decode steps across
  its scheduler loop, while each request keeps its own persistent, paged KV cache allocated
  for the request's full lifetime. A new chunk of input is processed *against* that
  already-resident cache, not as a fresh, contextless call. That's the concrete pattern to
  replicate here: a turn's KV-cache/hidden-state should persist across all of that turn's
  chunk calls, with each new audio chunk processed as an incremental extension of an ongoing
  request rather than a new, isolated one. Read vLLM's own engineering writeups on chunked
  prefill and its V1 scheduler loop (`schedule` → `execute` → `postprocess`, with per-request
  KV-cache blocks freed only when the request actually finishes) before designing this from
  scratch — the scheduling policy (prioritizing decode, chunking prefill to fit a token
  budget) is directly relevant even though the workload here is audio chunks arriving over
  time rather than one large prompt submitted up front. Also worth a look: how genuinely
  real-time streaming voice models (e.g. Kyutai's Moshi) structure their own streaming
  encoder/decoder state, since that's prior art for continuous audio specifically rather than
  chunked-text-prompt serving.
- **Language detection**: needs to happen early enough in a turn to route correctly (per the
  live pipeline's existing per-turn LID design) without waiting for the whole turn.
- **Turn-spanning**: chunk boundaries and turn boundaries are different things — a turn can
  span many chunks, and the session-state continuity above needs to persist across all of
  them, only resetting at genuine turn boundaries.

### 4.4 Self-clustering via iroh, with automatic hardware-based placement

Given `skdb` experience with consensus already exists, this section assumes competence with
the underlying primitives and focuses on the specific mechanism to build on: **`iroh`**
(peer connectivity: QUIC, dial-by-Ed25519-public-key, NAT traversal with relay fallback) plus
**`iroh-gossip`** (topic-based pub/sub overlay on top of it). This is a deliberate choice over
per-platform discovery (Cloud Map on ECS, Swarm's embedded DNS): `iroh` dials by key
regardless of what network the peer is actually on, so the same connectivity mechanism works
identically across ECS, Swarm, bare-metal, or a mix — no topology-specific adapter code is
needed for the mesh itself. There's real, directly-relevant prior art worth studying before
designing this fresh: **Mesh LLM**, a distributed AI inference project built on iroh, uses one
`iroh` connection per peer pair, demultiplexed by a single leading byte into multiple logical
stream types (gossip, inference traffic, route queries, peer-lifecycle events) — that's a
concrete, validated pattern for exactly this system's shape (a mesh that needs to carry both
cluster-coordination traffic and actual model-inference traffic between nodes) and worth
adopting rather than reinventing.

- **Bootstrap**: nodes still need to learn at least one peer's public key to join the mesh
  initially — this is the one piece that can reasonably stay platform-specific (a seed-peer
  list from environment/config, or using a platform's native discovery — Cloud Map, Swarm DNS
  — purely to exchange initial public keys before handing off to `iroh` for everything else).
  Don't build more platform-specific logic than this bootstrap step requires.
- **Cluster state**: node capacity (available hardware, currently-loaded models) and
  placement claims propagate via `iroh-gossip`. Consider `iroh-docs` (eventually-consistent,
  CRDT-backed key-value sync, part of the same ecosystem) for the shared cluster-state store
  itself, rather than reaching for `openraft`-style strong consistency — placement doesn't
  need linearizability, it needs to converge and self-correct, which fits gossip's actual
  consistency model well and avoids taking on a second, heavier coordination primitive
  alongside a mesh network that already has its own answer to this.
- **Automatic hardware-based placement, not configuration.** Each node determines its own
  available hardware (VRAM, CPU, whatever's relevant) at startup and advertises it via gossip
  — an admin should not need to hand-assign which models run where. Placement decisions are
  made locally by each node reacting to gossiped cluster state (capacity, current load,
  what's already placed where) rather than a central scheduler — this is consistent with
  gossip's eventually-consistent nature: a placement decision can occasionally race with
  another node's, and the system should self-heal (converge on a stable assignment) rather
  than requiring the race to be prevented up front.
- **Dynamic rebalancing**: placement isn't fixed once made — nodes should react to changing
  cluster conditions (a node joining/leaving, load shifting) and rebalance model placement
  accordingly, not just perform placement once at startup.
- **Request routing**: given the above, a request for a given catalog role gets routed to
  whichever node currently hosts it, discovered via the same gossiped cluster state — this
  falls out of the placement mechanism rather than needing a separate routing layer.
- **Session affinity as the default routing policy.** A given session's chunks should route
  back to the same node every time, rather than being load-balanced independently per chunk.
  This is what makes per-node continuous batching and paged KV-cache actually pay off for
  multi-tenant efficiency — many concurrent sessions' persistent state coexisting in one
  node's memory, interleaved by that node's own scheduler — without needing any cross-node
  cache-sharing infrastructure (the Mooncake/LMCache-style distributed KV-cache pattern is
  real prior art for that harder problem, but it's built for and validated on far larger,
  longer-context workloads than this system's — treat it as a reference to reach for only if
  profiling actually shows session affinity isn't sufficient, not something to build
  preemptively).
- **Generalize "session state" across everything that needs it, not just model inference
  state.** Session affinity isn't only about a turn's model KV-cache/hidden-state continuity
  (§4.3) — `live-streaming-quality-addendum-prd.md`'s in-session diarization clustering state
  and mid-session enrollment updates are the same underlying problem: per-session state that
  needs to either stay pinned to wherever it started, or have an explicit migration story if
  a session's work moves between nodes. Solve this once as a general placement/affinity
  concept, not per-feature.
- **Keep the placement data model generic, even though it only needs one shape today.**
  Represent "where does role X (or a given session) run" as a small structured `Placement`
  type — an ordered list of node references, even if it only ever holds one entry right now —
  rather than a bare single node reference. This is a cheap hedge, not day-0 implementation
  of anything: it means session affinity, future cross-node cache migration, and eventual
  pipeline-sharded model support (per the earlier iroh/Mesh LLM discussion — deliberately not
  a near-term goal given the model suite here is small enough to fit on one node) all become
  "add a new placement strategy" later rather than requiring a rework of the scheduler's core
  data model. `iroh`'s networking layer already supports this kind of extension cleanly (its
  custom-ALPN-plus-tagged-stream pattern, the same one Mesh LLM uses for its dedicated
  activation-transport protocol) — this data-model choice is the one piece on the placement
  side worth being deliberate about now.
- **Docker socket exposure** (deeper container-level self-introspection, if ever needed) is a
  genuine security tradeoff — host socket access from a container is a known
  privilege-escalation vector — weigh it deliberately rather than defaulting to it, especially
  for the Klarify/HIPAA deployment. Given `iroh` handles connectivity and gossip handles
  cluster state, it's not clear this is needed at all; flagged rather than assumed necessary.

## 5. Klarify pipeline replacement

Maps this system's responsibilities onto the three services it replaces — same functional
scope, not more:

| Current (Klarify) | Replaced by | Explicitly NOT replaced |
|---|---|---|
| Upload service (Bun WebSocket on ECS; durable commit to EFS/S3/Postgres; final-audio upload to S3; webhook to begin processing) | This system's ingestion path — durable audio commit, equivalent completion signal. Supports both Klarify's current offline-upload style and, when Klarify moves to streaming, `live-transcription-prd.md` §17's offline-quality progressive delivery mode, so the transition doesn't require touching this system again | — |
| FFmpeg service (ECS; pulls from S3; ffmpeg preprocessing — silence removal, track merging; submits to AssemblyAI; persists results; **builds notes/summaries/insights from the transcript via LLM**) | Audio preprocessing (via this system's DSP utilities) and the transcription+diarization+speaker-labeling submission step | **The LLM-driven note/summary/insight generation stays where it is** — this system does not attempt any generative content understanding of the transcript, per `transcription-pipeline-prd.md`'s classifier-vs-generative distinction |
| AssemblyAI (transcription, diarization, speaker labeling) | This system's ASR + diarization + speaker-labeling pipeline. Klarify's initial integration only wires up what it currently uses, but the underlying system targets broad AssemblyAI audio-intelligence feature parity as a general goal (entity/sentiment/topic detection, PII redaction, content moderation, profanity filtering) — not frozen to Klarify's present-day usage, since both Klarify and this project's other uses may want more of it later | Auto-chapters and abstractive summarization specifically — generative, stays excluded per the same non-goal as the note-generation row above |

Deployment target: ECS Fargate, matching Klarify's existing experience and HIPAA-certified
account. Final output delivered via webhook — using this system's own API/SDK shape (§1),
not an AssemblyAI-mimicking format. This means **Klarify's existing webhook receiver needs to
be updated** to consume this system's actual output shape rather than a drop-in-compatible
one — that's an accepted, deliberate consequence of not constraining this system's design to
someone else's API surface, not an oversight.

## 6. Relationship to the other documents

- Requirements source, not duplicated: `transcription-pipeline-prd.md` (async accuracy
  pipeline design — escalation/ROVER/keyterms/diarization), `live-transcription-prd.md`
  (session/turn model, authentication, multi-stream), `client-audio-sdk-prd.md` (client-side
  contract this system's live endpoints need to keep honoring), `voice-agent-prd.md`
  (wake-phrase/barge-in/turn-taking — this is what Samantha needs from this system),
  `tts-streaming-prd.md` (TTS model selection and delivery), and
  `live-streaming-quality-addendum-prd.md` (offline-quality progressive delivery,
  mid-session enrollment, and in-session diarization state — all sources of the per-session
  state this document's placement design in §4.4 needs to account for). All of these except
  this document are frozen — real implementation work has begun against them.
- This system is an alternative **implementation strategy** for those requirements — a
  Candle-based, self-hosted-cluster-aware Rust runtime instead of the
  vLLM/vLLM-Omni/sherpa-onnx-based approach those documents currently specify. It is not a
  new set of product requirements.

## 7. Suggested build order

1. Model registry (§4.1) and backend traits (§4.2) — get the pluggable-catalog mechanism
   working with a trivial passthrough backend before wiring in real models.
2. Benchmark suite scaffolding (§2, §3) — build the pluggable per-capability harness
   structure, starting with the `DiarizationBackend` evaluation (§3) since it's the most
   immediately actionable, but establish the suite as multi-capability from the start rather
   than diarization-only tooling that gets generalized later.
3. TTS via `any_tts`/Candle for Qwen3-TTS — validate against the existing vLLM-Omni-based
   `tts-primary` for latency/quality before going further.
4. ASR via Candle (Whisper is confirmed available; Qwen3-ASR coverage needs verification —
   flagged in Open Questions).
5. Streaming/chunked-with-carried-state design (§4.3) — prototype cross-chunk session
   continuity specifically, since this is the piece with no existing prior art to lean on.
6. Self-clustering (§4.4) — start with `iroh`/`iroh-gossip` peer connectivity and the
   bootstrap mechanism for one topology (ECS, matching Klarify's actual target), then
   cluster-state propagation and placement, since connectivity has to work before placement
   logic has anything to react to.
7. Klarify pipeline replacement (§5) as an end-to-end integration, validated against real
   (de-identified/test) audio before any production cutover consideration.

## 8. Assumptions (flag back if wrong, don't silently override)

- Candle's model coverage for Qwen3-ASR specifically is unconfirmed — strong TTS coverage
  was found (`any_tts`), only Whisper was confirmed on the ASR side. Treat Qwen3-ASR support
  as something to verify or build, not assume exists.
- This system's Klarify-facing output is its own custom shape, not AssemblyAI-compatible —
  Klarify's webhook receiver is expected to be updated to match, not the other way around.
- `iroh`/`iroh-gossip` handle peer connectivity and cluster-state propagation uniformly across
  all deployment topologies — platform-specific mechanisms (Cloud Map, Swarm DNS) are only
  used for initial bootstrap (learning a first peer's public key), not as an ongoing
  discovery layer.
- Placement and rebalancing are eventually-consistent by design (gossip-based, self-healing)
  rather than strongly consistent — occasional transient placement races are expected and
  should self-correct, not be prevented via heavier coordination (e.g. Raft).

## 9. Open questions for me (ask before deciding)

- Whether Qwen3-ASR needs a from-scratch Candle port, or whether one exists that wasn't
  surfaced in the initial research pass — worth a dedicated search/prototype spike before
  committing to the ASR side of this migration.
- Exactly which cluster-state facts need to propagate via gossip for placement to work well
  in practice (raw hardware specs, current load, model-load latency history, something else)
  — §4.4 establishes the mechanism (gossip + local decisions) but not the full signal set a
  node needs to make a good placement decision.
- Whether `iroh-docs` is the right fit for shared cluster state or whether something built
  directly on `iroh-gossip` without the CRDT-document layer is a better match for
  placement-claim-style data specifically — worth a small prototype comparison rather than
  committing from documentation alone.