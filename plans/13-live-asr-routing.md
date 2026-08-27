# Phase 13: Live ASR — Turn Detection & Language Routing

**Goal**: Add VAD-based turn detection to the live-gateway audio path, run language identification (LID) at each turn start via sherpa-onnx, and route audio chunks to fast-tier (per-language) or fallback (broad multilingual) streaming ASR models. Partial and final text events streamed back to the client over the existing WebSocket connection.

**Dependencies**: Phase 12 (live-gateway with chunk reception + dual-tee recording), Phase 02 (asr-live-fallback + asr-live-fast-en model services).

---

## Architecture (this phase)

```
Client WebSocket (existing, Phase 12)
    │
    │  audio chunks arrive per session
    ▼
┌──────────────────────────────────────────────────────┐
│  live-gateway (Phase 12 base, this phase extends)    │
│                                                      │
│  ┌──────────────────┐                                │
│  │  turn_detector    │  earshot VAD per session      │
│  │  (VAD state       │  speech/silence frame tracking │
│  │   machine)        │  → emit TurnStart / TurnEnd   │
│  └────────┬─────────┘                                │
│           │  turn start: buffer ~1s of audio         │
│           ▼                                          │
│  ┌──────────────────┐                                │
│  │  language_id      │  sherpa-onnx SpokenLangID     │
│  │  (LID classifier) │  → (lang_code, confidence)    │
│  └────────┬─────────┘                                │
│           │  (lang_code, confidence)                  │
│           ▼                                          │
│  ┌──────────────────┐                                │
│  │  model_router     │  config-driven language map   │
│  │  (fast vs         │  en→ws://asr-live-fast-en     │
│  │   fallback)       │  zh→ws://asr-live-fast-zh     │
│  └───┬──────┬───────┘  *→ws://asr-live-fallback     │
│      │      │                                        │
│      ▼      ▼                                        │
│  ┌──────────────┐  ┌──────────────────┐             │
│  │ fast model   │  │ fallback model   │             │
│  │ (per-lang)   │  │ (multilingual)   │             │
│  └──────┬───────┘  └────────┬─────────┘             │
│         │                    │                        │
│         └────────┬───────────┘                        │
│                  ▼                                    │
│  ┌──────────────────┐                                │
│  │  event_relay      │  partial/final text events     │
│  │  (forward to      │  word_refs for correction      │
│  │   client WS)      │  store final in session state  │
│  └──────────────────┘                                │
│                                                      │
│  Events streamed to client:                          │
│    { type: "turn_start", language: "en", ts: ... }   │
│    { type: "partial",   text: "...", word_refs: .. } │
│    { type: "partial",   text: "more..." }  (replaces) │
│    { type: "final",     text: "...", word_refs: .. } │
│    { type: "turn_end",  ts: ... }                    │
└──────────────────────────────────────────────────────┘
```

**Data flow per turn:**

1. Audio chunks arrive at live-gateway → feed to turn_detector (VAD)
2. VAD detects speech start → buffer ~1s audio, emit `turn_start` event
3. Buffered audio → language_id (sherpa-onnx) → `{ lang_code, confidence }`
4. If confidence < 0.5 OR LID unavailable → route to fallback
5. If lang_code in fast_languages config → connect to fast model WS
6. If lang_code NOT in fast_languages → connect to fallback WS
7. Route all subsequent chunks for this turn to selected model
8. Model emits partials → event_relay forwards to client immediately
9. VAD detects threshold silence → emit `turn_end`, flush model connection
10. Final text assembled, stored in session state (Redis), streamed to client

> **Progressive delivery hook (Phase 25 / addendum §3).** At step 9's `turn_end`, if the
> session's `progressive_offline_quality` flag is set, the turn's audio is *also* eligible for
> automatic submission to the async pipeline (Phase 25 Task 2) — continuously, not gated behind
> `submit-for-processing`. This phase only needs to emit a clean `turn_end` boundary with enough
> info (turn audio span, `turn_id`) for Phase 25 to act on; the actual submission logic lives
> there, not here. The `turn_end` event is the single trigger point for both rolling correction
> (Phase 15) and progressive delivery (Phase 25).

---

## Detailed Tasks

### Task 1: Turn detection in live-gateway

- **WHERE**: `services/live-gateway/src/turn_detector.rs`
- **HOW** (TDD — write turn detection tests first on synthetic audio):
  - `turn_detector.rs`: Module containing:
    ```rust
    use earshot::{Vad, VadConfig, VadDecision};

    /// Per-session turn state machine
    #[derive(Debug)]
    pub struct TurnDetector {
        vad: Vad,
        /// Frames of consecutive silence counted
        silence_frame_count: u32,
        /// Config: silence duration (ms) that marks turn end
        silence_threshold_ms: u32,
        /// Config: audio sample rate (Hz)
        sample_rate: u32,
        /// Audio buffer accumulated at turn start for LID
        lid_buffer: Vec<f32>,
        /// Duration of audio to buffer for LID (samples)
        lid_buffer_duration_samples: usize,
        /// Current state of the turn detector
        state: TurnState,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TurnState {
        /// No speech detected, waiting for turn start
        Silent,
        /// Speech in progress
        Speaking,
    }

    #[derive(Debug, Clone)]
    pub enum TurnEvent {
        /// First speech frame after threshold silence
        TurnStart { timestamp: f64 },
        /// Threshold silence reached after speaking
        TurnEnd { timestamp: f64 },
        /// Non-boundary frame, just for bookkeeping
        Ongoing,
    }

    impl TurnDetector {
        pub fn new(config: TurnDetectorConfig) -> Self;

        /// Feed a chunk of audio samples (f32, mono, 16kHz).
        /// Returns an optional turn boundary event.
        pub fn process_chunk(&mut self, samples: &[f32]) -> TurnEvent;

        /// Drain the LID buffer accumulated at turn start.
        /// Called once at turn start to feed the language ID model.
        pub fn drain_lid_buffer(&mut self) -> Vec<f32>;

        /// Reset state for a new turn (called after turn end or session init).
        pub fn reset(&mut self);
    }
    ```
  - `TurnDetectorConfig`:
    ```rust
    #[derive(Debug, Clone, serde::Deserialize)]
    pub struct TurnDetectorConfig {
        /// Silence duration (ms) to mark turn end. Default: 800.
        #[serde(default = "default_silence_threshold_ms")]
        pub silence_threshold_ms: u32,
        /// Audio sample rate. Default: 16000.
        #[serde(default = "default_sample_rate")]
        pub sample_rate: u32,
        /// Duration of audio (seconds) to buffer for LID at turn start. Default: 1.0.
        #[serde(default = "default_lid_buffer_secs")]
        pub lid_buffer_secs: f32,
    }
    ```
  - Integration into live-gateway audio path:
    - `services/live-gateway/src/session.rs`: Add `turn_detector: TurnDetector` field per session.
    - On each incoming audio chunk: call `turn_detector.process_chunk(samples)`
    - On `TurnStart`: emit `{ "type": "turn_start", "ts": ... }` on WebSocket, begin accumulating LID buffer
    - On `TurnEnd`: emit `{ "type": "turn_end", "ts": ... }`, finalize current turn, reset detector
    - Turns are per-session, not per-connection. Key by `session_id`.
  - Tests (`services/live-gateway/tests/turn_detector.rs`):
    - `test_silence_then_speech_triggers_turn_start`: Feed 2s silence → 0.5s speech. Assert `TurnStart` emitted at first speech sample.
    - `test_speech_then_threshold_silence_triggers_turn_end`: Feed 2s speech → 800ms silence. Assert `TurnEnd` emitted after threshold silence.
    - `test_brief_silence_does_not_trigger_turn_end`: Feed speech → 400ms silence → speech. Assert no `TurnEnd` (gap below threshold).
    - `test_lid_buffer_accumulates_at_turn_start`: Start turn → feed 1s speech → `drain_lid_buffer()` returns ~16000 samples.
    - `test_lid_buffer_drained_on_turn_end`: Start turn, feed audio, end turn → drain called, buffer empty after drain.
    - `test_multiple_turns_per_session`: Feed speech→silence→speech→silence. Assert correct boundary events for both turns.
    - `test_reset_clears_state`: Process some audio, call `reset()`, feed silence. Assert no TurnStart (fresh start).
    - `test_different_silence_thresholds`: Config with 400ms threshold → turn end fires after 400ms.
  - Fixture: Generate synthetic audio programmatically in test — sine wave for "speech", zeros for "silence". No external files needed.
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p live-gateway --test turn_detector` — all 8 tests pass. Turn boundaries correct on synthetic fixtures.

### Task 2: Language identification (LID)

- **WHERE**: `services/live-gateway/src/language_id.rs`
- **HOW** (TDD — mock LID model for routing logic tests):
  - `language_id.rs`: Module containing:
    ```rust
    use std::sync::Arc;

    /// Language identification result
    #[derive(Debug, Clone, serde::Serialize)]
    pub struct LidResult {
        /// ISO 639-1 language code: "en", "zh", "ko", "hi", "fr", etc.
        pub language_code: String,
        /// Confidence score 0.0–1.0
        pub confidence: f32,
    }

    /// Trait abstracting the LID model — enables mocking in tests
    #[async_trait::async_trait]
    pub trait LanguageIdentifier: Send + Sync {
        /// Run language identification on audio samples.
        /// Returns detected language + confidence, or None if identification failed.
        async fn identify(&self, samples: &[f32], sample_rate: u32) -> Option<LidResult>;
    }

    /// Real implementation using sherpa-onnx SpokenLanguageIdentification
    pub struct SherpaLanguageIdentifier {
        lid: sherpa_onnx::SpokenLanguageIdentification,
        /// Minimum confidence to accept a result (default 0.5)
        min_confidence: f32,
    }

    #[async_trait::async_trait]
    impl LanguageIdentifier for SherpaLanguageIdentifier {
        async fn identify(&self, samples: &[f32], sample_rate: u32) -> Option<LidResult> {
            let result = tokio::task::spawn_blocking({
                let lid = self.lid.clone();
                let samples = samples.to_vec();
                move || lid.compute(&samples, sample_rate)
            })
            .await
            .ok()?;

            let lang_code = result.lang()?;
            let confidence = result.confidence();

            if confidence < self.min_confidence {
                return None; // below threshold → caller routes to fallback
            }

            Some(LidResult {
                language_code: lang_code,
                confidence,
            })
        }
    }

    impl SherpaLanguageIdentifier {
        pub fn from_model_path(path: &str, min_confidence: f32) -> Result<Self>;
    }

    /// LID configuration
    #[derive(Debug, Clone, serde::Deserialize)]
    pub struct LidConfig {
        /// Path to sherpa-onnx LID model file
        pub model_path: String,
        /// Confidence floor for LID result (default 0.5)
        #[serde(default = "default_min_confidence")]
        pub min_confidence: f32,
        /// Sample rate expected by the LID model
        #[serde(default = "default_lid_sample_rate")]
        pub sample_rate: u32,
    }
    ```
  - Integration into live-gateway session flow:
    - `services/live-gateway/src/session.rs`: On `TurnStart` event, drain LID buffer from `turn_detector`, call `language_id.identify(lid_buffer, sample_rate)`.
    - If `Some(result)` and `result.confidence >= min_confidence`: emit `{ "type": "turn_start", "language": "en", "confidence": 0.92 }` on WebSocket. Use result for routing.
    - If `None` (low confidence or model error): emit `{ "type": "turn_start", "language": null, "confidence": 0.0 }`. Route to fallback.
    - Cache LID result per turn — don't re-run mid-turn.
    - If LID model fails to load at startup: log WARN, set `language_identifier` to `None`. All turns route to fallback (graceful degradation). Live-gateway still starts.
  - Tests (`services/live-gateway/tests/language_id.rs`):
    - `test_lid_high_confidence_returns_result`: Mock LID returning `("en", 0.95)` → `identify()` returns `Some(LidResult { lang: "en", conf: 0.95 })`.
    - `test_lid_low_confidence_returns_none`: Mock LID returning `("en", 0.3)` → `identify()` returns `None`.
    - `test_lid_model_unavailable_returns_none`: Mock LID returning error → `identify()` returns `None`.
    - `test_lid_routing_high_confidence_routes_to_fast`: Integration test: mock LID returns `("en", 0.9)`, assert model_router selects fast-en URL.
    - `test_lid_routing_low_confidence_routes_to_fallback`: Mock LID returns `None`, assert model_router selects fallback URL.
    - `test_lid_result_cached_per_turn`: Call `identify()` once for a turn → second call within same turn returns cached result (no re-invocation of model).
    - `test_lid_called_only_at_turn_start`: Feed mid-turn audio chunks → LID NOT called.
  - Test utilities: `MockLanguageIdentifier` implementing the trait with pre-programmed results.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p live-gateway --test language_id` — all routing logic + graceful degradation tests pass.

### Task 3: ASR model routing (fast vs fallback)

- **WHERE**: `services/live-gateway/src/model_router.rs`
- **HOW** (TDD — routing logic tests with mock model connections):
  - `model_router.rs`: Module containing:
    ```rust
    use std::collections::HashMap;
    use tokio_tungstenite::WebSocketStream;

    /// Holds the routing table and manages per-turn model connections
    pub struct ModelRouter {
        /// Map of language_code → WebSocket URL for fast-tier models
        fast_models: HashMap<String, String>,
        /// WebSocket URL for the fallback (broad multilingual) model
        fallback_url: String,
        /// Minimum LID confidence to trust fast-tier routing
        min_lid_confidence: f32,
    }

    /// Configuration for model routing
    #[derive(Debug, Clone, serde::Deserialize)]
    pub struct ModelRouterConfig {
        /// Fallback model WebSocket URL
        pub fallback_url: String,
        /// Fast-tier language map: `{ "en": "ws://asr-live-fast-en:8080/stream", "zh": "...", ... }`
        #[serde(default)]
        pub fast_languages: HashMap<String, String>,
        /// Minimum LID confidence for fast-tier routing (default 0.5)
        #[serde(default = "default_min_lid_confidence")]
        pub min_lid_confidence: f32,
    }

    /// Represents an active connection to an ASR model for one turn
    pub struct ModelConnection {
        stream: WebSocketStream<...>,
        model_url: String,
        model_type: ModelType,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum ModelType {
        /// Dedicated per-language fast model
        Fast { language: String },
        /// Broad multilingual fallback model
        Fallback,
    }

    impl ModelRouter {
        pub fn new(config: ModelRouterConfig) -> Self;

        /// Select which model to use for a given turn.
        /// Returns the model URL and type.
        pub fn select_model(&self, lid_result: Option<&LidResult>) -> ModelSelection;

        /// Connect to a model's WebSocket endpoint.
        /// On connection failure: if fast model fails, retry with fallback.
        pub async fn connect(&self, selection: &ModelSelection) -> Result<ModelConnection>;
    }

    #[derive(Debug, Clone)]
    pub struct ModelSelection {
        pub url: String,
        pub model_type: ModelType,
    }
    ```
  - Routing logic in `select_model()`:
    ```rust
    pub fn select_model(&self, lid_result: Option<&LidResult>) -> ModelSelection {
        // Confidence gate: if LID result is missing or below threshold, use fallback
        let lid = match lid_result {
            Some(r) if r.confidence >= self.min_lid_confidence => r,
            _ => return ModelSelection {
                url: self.fallback_url.clone(),
                model_type: ModelType::Fallback,
            },
        };

        // Fast-tier lookup
        if let Some(fast_url) = self.fast_models.get(&lid.language_code) {
            ModelSelection {
                url: fast_url.clone(),
                model_type: ModelType::Fast {
                    language: lid.language_code.clone(),
                },
            }
        } else {
            ModelSelection {
                url: self.fallback_url.clone(),
                model_type: ModelType::Fallback,
            }
        }
    }
    ```
  - Connection lifecycle per turn:
    - Turn start: `model_router.connect(selection)` → establishes WebSocket to model
    - During turn: route all audio chunks via the connection
    - Turn end: close connection gracefully (send close frame, drain)
    - Connection failure mid-turn:
      1. Attempt reconnect to same model (1 retry)
      2. If retry fails: fall back to fallback model connection
      3. If fallback also fails: emit `{ "type": "error", "message": "ASR model unavailable" }` on client WebSocket, mark turn as failed
  - Session state: `services/live-gateway/src/session.rs` holds `Option<ModelConnection>` for the active turn. At turn end, `take()` the connection and close it.
  - Tests (`services/live-gateway/tests/model_router.rs`):
    - `test_fast_language_routes_to_fast_model`: LID → `("en", 0.9)`, fast_languages has `"en"` → selection is `ModelType::Fast { lang: "en" }`.
    - `test_unknown_language_routes_to_fallback`: LID → `("xx", 0.9)`, not in fast_languages → selection is `ModelType::Fallback`.
    - `test_low_confidence_routes_to_fallback`: LID → `("en", 0.3)`, below threshold → selection is `ModelType::Fallback` even though "en" is in fast_languages.
    - `test_missing_lid_routes_to_fallback`: LID → `None` → selection is `ModelType::Fallback`.
    - `test_fast_connection_failure_falls_back_to_fallback`: Simulate fast model connection refused → `connect()` retries with fallback URL → succeeds. Assert `ModelType::Fallback` in resulting connection.
    - `test_fallback_connection_failure_returns_error`: Both fast and fallback refuse → `connect()` returns error. Assert caller handles without panic.
    - `test_mixed_language_session_per_turn_routing`: Session with two turns: Turn 1 "en" → fast-en, Turn 2 "zh" → fast-zh (if configured) or fallback. Assert different connections per turn.
    - `test_connection_cleanup_on_turn_end`: Connect to model → close → assert WebSocket closed cleanly, no leaked resources.
  - Test utilities: stub WebSocket server using `tokio_tungstenite` that echoes received messages, simulating model behavior.
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p live-gateway --test model_router` — all routing + degradation tests pass.

### Task 4: Partial/final text event relay

- **WHERE**: `services/live-gateway/src/event_relay.rs`
- **HOW** (TDD — mock ASR output, assert client WebSocket messages):
  - `event_relay.rs`: Module containing:
    ```rust
    /// Partial text result from ASR model (may be revised)
    #[derive(Debug, Clone, serde::Serialize)]
    #[serde(tag = "type", rename = "partial")]
    pub struct PartialTextEvent {
        pub text: String,
        pub ts: f64,
        /// Stable per-word references for correction targeting (Phase 15)
        pub word_refs: Vec<WordRef>,
    }

    /// Final text result at turn end
    #[derive(Debug, Clone, serde::Serialize)]
    #[serde(tag = "type", rename = "final")]
    pub struct FinalTextEvent {
        pub text: String,
        pub ts: f64,
        pub word_refs: Vec<WordRef>,
    }

    /// Stable reference to a word for correction pass
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    pub struct WordRef {
        pub index: u32,
        pub word: String,
        pub start_ms: Option<f64>,
        pub end_ms: Option<f64>,
        pub confidence: f32,
    }

    /// Relays ASR model output to the client WebSocket
    pub struct EventRelay;

    impl EventRelay {
        /// Forward a partial text event to the client WebSocket immediately.
        /// No buffering — each partial is sent as soon as received from the model.
        pub async fn relay_partial(
            ws_sender: &mut WsOutgoing,
            event: PartialTextEvent,
        ) -> Result<()>;

        /// Forward a final text event to the client WebSocket.
        /// Also stores the final text in session state (Redis) for the correction pass.
        pub async fn relay_final(
            ws_sender: &mut WsOutgoing,
            event: FinalTextEvent,
            session_state: &SessionState,
        ) -> Result<()>;
    }
    ```
  - Model-facing side — receiving events from ASR model WebSocket:
    - `services/live-gateway/src/model_reader.rs`: Reads incoming messages from `ModelConnection` WebSocket.
    - Parses JSON frames from the model:
      ```rust
      #[derive(Debug, Clone, serde::Deserialize)]
      #[serde(tag = "type")]
      pub enum ModelMessage {
          #[serde(rename = "partial")]
          Partial {
              text: String,
              ts: f64,
              word_refs: Vec<WordRef>,
          },
          #[serde(rename = "final")]
          Final {
              text: String,
              ts: f64,
              word_refs: Vec<WordRef>,
          },
      }
      ```
    - On `Partial`: strip the `type` tag, forward to `EventRelay::relay_partial()` → client WebSocket.
    - On `Final`: forward to `EventRelay::relay_final()` → client WebSocket + session state store.
  - Session state integration:
    - `services/live-gateway/src/session_state.rs` (or extend Phase 12 session):
      ```rust
      pub struct TurnTranscript {
          pub turn_index: u32,
          pub language: Option<String>,
          pub partial_texts: Vec<PartialTextEvent>,  // for debugging/audit
          pub final_text: Option<FinalTextEvent>,
          pub model_type: ModelType,
      }

      pub struct SessionState {
          pub session_id: String,
          pub turns: Vec<TurnTranscript>,
          // ... existing Phase 12 fields ...
      }
      ```
    - On each `Final` event: push a new `TurnTranscript` to `session.turns`.
    - Store in Redis under `session:{session_id}` for retrieval by correction pass (Phase 15).
  - Partial revision behavior:
    - Streaming ASR models may revise partials as more audio context arrives.
    - Client should replace the previous partial display with the latest partial.
    - `word_refs` in partials: indices are stable — word 3 in partial 1 is the same word as word 3 in partial 2. This stability enables correction events (Phase 15) to target specific words by `index`.
  - Tests (`services/live-gateway/tests/event_relay.rs`):
    - `test_partial_forwarded_to_client_immediately`: Feed model message `Partial { text: "hello", ... }` → assert client WebSocket receives identical JSON within 50ms.
    - `test_multiple_partials_forwarded_in_order`: Three sequential partials → client WebSocket receives all three, in order, with increasing text.
    - `test_final_replaces_last_partial`: Send partial → send final with different text → client sees partial then final. Event relay does not filter (that's the client's job), but `TurnTranscript.final_text` stores only the final.
    - `test_final_stored_in_session_state`: Send final text → assert `SessionState.turns` has new `TurnTranscript` with `final_text` set.
    - `test_word_refs_stable_across_partials`: Partial 1 has word_refs for words 0-2. Partial 2 (revision) has word_refs for words 0-5; word 2's index stays 2. Assert index stability.
    - `test_model_message_parsing_rejects_unknown_types`: Unknown `type` field → logged as WARN, ignored (not forwarded to client).
    - `test_turn_transcript_accumulates_across_turns`: Two turns, each with a final. Assert `session.turns.len() == 2`, each has correct `turn_index` and `language`.
  - Test utilities: mock model WebSocket endpoint that emits pre-programmed JSON frames.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p live-gateway --test event_relay` — event forwarding, word_ref stability, session state accumulation all pass.

### Task 5: E2E live ASR integration test

- **WHERE**: `tests/e2e/live_asr.rs`
- **HOW** (TDD — write all scenarios RED first):
  - `tests/e2e/live_asr.rs`: Full-stack integration test.
  - Test harness setup (`tests/e2e/fixtures/live_harness.rs`):
    ```rust
    /// Start the live stack: redis + live-gateway + asr-live-fast-en + asr-live-fallback
    pub struct LiveStack {
        pub redis: RedisContainer,
        pub gateway: GatewayContainer,
        pub fast_en: AsrLiveFastEnContainer,
        pub fallback: AsrLiveFallbackContainer,
    }

    impl LiveStack {
        pub async fn start() -> Self;

        /// Create a WebSocket connection to the live-gateway
        pub async fn connect(&self) -> WebSocketStream;

        /// Send an audio chunk over the WebSocket
        pub async fn send_audio_chunk(ws: &mut WebSocketStream, chunk: AudioChunk);

        /// Read the next JSON event from the WebSocket
        pub async fn recv_event(ws: &mut WebSocketStream) -> LiveEvent;

        /// Helper: send synthetic English audio (pre-recorded or generated)
        pub async fn send_english_audio(ws: &mut WebSocketStream, frames: Vec<AudioChunk>);

        /// Helper: send synthetic non-English audio
        pub async fn send_mandarin_audio(ws: &mut WebSocketStream, frames: Vec<AudioChunk>);
    }
    ```
  - Structured events for assertions:
    ```rust
    #[derive(Debug, serde::Deserialize)]
    #[serde(tag = "type")]
    pub enum LiveEvent {
        #[serde(rename = "turn_start")]
        TurnStart {
            language: Option<String>,
            confidence: Option<f32>,
            ts: f64,
        },
        #[serde(rename = "partial")]
        Partial {
            text: String,
            ts: f64,
            word_refs: Vec<WordRefJson>,
        },
        #[serde(rename = "final")]
        Final {
            text: String,
            ts: f64,
            word_refs: Vec<WordRefJson>,
        },
        #[serde(rename = "turn_end")]
        TurnEnd { ts: f64 },
    }
    ```
  - Test scenarios:
    1. **English audio routed to fast-en model**:
       - Start full stack. Create session + WebSocket connect.
       - Send ~3 seconds of English speech audio.
       - Assert: `turn_start` event received with `language: "en"` and `confidence > 0.5`.
       - Assert: partial events streamed with increasing text content.
       - Assert: `turn_end` event received.
       - Assert: final text at turn_end is a complete sentence (non-empty, contains expected words).
       - Verify routing: check fast-en model service logs or metrics endpoint — assert it received audio chunks. Check fallback model service — assert it received zero chunks for this turn.
    2. **Non-English audio (Mandarin) routed to fallback**:
       - Send ~3 seconds of Mandarin speech.
       - Assert: `turn_start` with `language: "zh"` (or `null` if LID doesn't support zh).
       - Assert: routed to fallback model (not in fast-tier config for this test).
       - Assert: partial events still streamed.
       - Assert: final text at turn_end.
    3. **Mixed-language session: per-turn routing**:
       - Send English audio → silence gap (1.5s) → Mandarin audio.
       - Assert: Turn 1 `turn_start` has `language: "en"`, routed to fast-en.
       - Assert: Turn 2 `turn_start` has `language: "zh"` (or fallback), routed to fallback.
       - Assert: Turn 1 `turn_end` before Turn 2 `turn_start`.
       - Assert: Two distinct final texts, one per turn.
    4. **Low LID confidence → fallback routing**:
       - Configure LID min_confidence = 0.9. Send audio known to produce confidence ~0.6.
       - Assert: `turn_start` with `language: "en"` but `confidence < 0.9`.
       - Assert: routed to fallback model despite "en" being in fast-tier.
    5. **Fast model connection failure → graceful fallback**:
       - Stop the fast-en model service. Send English audio.
       - Assert: gateway detects connection failure to fast-en.
       - Assert: falls back to fallback model automatically.
       - Assert: partials and final text still delivered to client (via fallback).
       - Assert: no WebSocket error sent to client (graceful degradation).
    6. **Partial text revision behavior**:
       - Send English audio, collect all partial events.
       - Assert: partials arrive in order.
       - Assert: later partials have more words (or different text) than earlier ones.
       - Assert: word_refs indices are stable across revisions (word 3 is always word 3).
    7. **Latency check: first partial within 1s**:
       - Send English audio chunk. Start timer.
       - Assert: first `partial` event received within 1000ms of audio sent.
       - Note: this is a soft assertion — warn if exceeded but don't fail in CI (network variance). Fail locally.
    8. **Turn boundaries with brief pauses**:
       - Send speech → 400ms pause → speech. (Below default 800ms threshold)
       - Assert: single turn (one turn_start, one turn_end), not two turns.
       - Assert: final text contains content from both speech segments.
    9. **Silence before first turn**:
       - Connect → send 2s silence → send speech.
       - Assert: turn_start fires at first speech, not during silence.
  - Test audio fixtures:
    - `tests/e2e/fixtures/audio/en_hello.wav`: 3s, "Hello, this is a test of the live transcription system."
    - `tests/e2e/fixtures/audio/zh_hello.wav`: 3s, Mandarin equivalent.
    - `tests/e2e/fixtures/audio/mixed_en_zh.wav`: 6s with 1.5s silence gap between turns.
    - Can use TTS-generated audio or pre-recorded samples. Include script to generate them.
  - Docker compose additions (`docker/docker-compose.yml`):
    ```yaml
    services:
      live-gateway:
        build: ../services/live-gateway
        ports: ["8090:8090", "8091:8091"]
        environment:
          - REDIS_URL=redis://redis:6379
          - LIVE__TURN_DETECTOR__SILENCE_THRESHOLD_MS=800
          - LIVE__LID__MODEL_PATH=/models/sherpa-onnx-lid/model.onnx
          - LIVE__LID__MIN_CONFIDENCE=0.5
          - LIVE__MODEL_ROUTER__FALLBACK_URL=ws://asr-live-fallback:8080/stream
          - LIVE__MODEL_ROUTER__FAST_LANGUAGES__EN=ws://asr-live-fast-en:8080/stream
          - LIVE__MODEL_ROUTER__MIN_LID_CONFIDENCE=0.5
        volumes:
          - "./models:/models:ro"
        depends_on:
          - redis
          - asr-live-fast-en
          - asr-live-fallback

      asr-live-fallback:  # from Phase 02
        build: ../services/asr-live-fallback
        ports: ["8092:8080"]
        volumes: ["./models:/models:ro"]

      asr-live-fast-en:   # from Phase 02
        build: ../services/asr-live-fast-en
        ports: ["8093:8080"]
        volumes: ["./models:/models:ro"]
    ```
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test live_asr` — all 9 scenarios pass. Run 3x, no flake.

---

## Configuration Design

All tunables exposed via the live-gateway's configuration file or environment variables. Defaults chosen for typical conversational audio.

```toml
# services/live-gateway/config/default.toml

[live.turn_detector]
# Silence duration (ms) to mark turn end
silence_threshold_ms = 800
# Audio sample rate expected by VAD
sample_rate = 16000
# Seconds of audio to buffer for LID at turn start
lid_buffer_secs = 1.0

[live.lid]
# Path to sherpa-onnx LID ONNX model
model_path = "/models/sherpa-onnx-lid/model.onnx"
# Minimum confidence to trust LID result (float 0.0–1.0)
min_confidence = 0.5
# Sample rate expected by LID model
sample_rate = 16000

[live.model_router]
# Fallback (broad multilingual) model WebSocket URL
fallback_url = "ws://asr-live-fallback:8080/stream"
# Fast-tier per-language model URLs
[live.model_router.fast_languages]
en = "ws://asr-live-fast-en:8080/stream"
zh = "ws://asr-live-fast-zh:8080/stream"
ko = "ws://asr-live-fast-ko:8080/stream"
hi = "ws://asr-live-fast-hi:8080/stream"
# Minimum LID confidence required for fast-tier routing (default: 0.5)
min_lid_confidence = 0.5
```

---

## Acceptance Criteria

- [ ] Turn detection: VAD correctly marks turn boundaries based on silence threshold
- [ ] LID runs at turn start on buffered ~1s audio and emits language in `turn_start` event
- [ ] Fast-tier model selected when language matches configured set AND confidence ≥ threshold
- [ ] Fallback model selected when language NOT in fast-tier set OR confidence < threshold
- [ ] Audio chunks routed to correct model per turn (different turns may use different models)
- [ ] Partial text events streamed to client immediately (no buffering)
- [ ] Final text sent at `turn_end` with `word_refs` for correction targeting
- [ ] Model connection failure → automatic fallback to fallback model (graceful degradation)
- [ ] LID model unavailable at startup → live-gateway still starts, all turns route to fallback
- [ ] Latency: first partial within 1s of audio under good conditions
- [ ] Mixed-language sessions: per-turn routing works correctly across language switches
- [ ] Turn state machine resets cleanly between turns (no state bleed)
- [ ] Session state stores `TurnTranscript` with `word_refs` for correction pass (Phase 15)
- [ ] `turn_end` carries enough info (turn audio span / `turn_id`) for Phase 25 progressive-delivery auto-submit to act on
- [ ] All live model services have `/health` endpoints responding (dependency from Phase 02)
- [ ] `docker compose up` starts redis + live-gateway + asr-live-fast-en + asr-live-fallback
- [ ] Live-gateway health endpoint `GET /health` returns 200 with subsystem status (VAD, LID, router)
- [ ] No panic on malformed model messages; unknown types logged and ignored

---

## Commit Strategy

Branch: `phase-13-live-asr`

Atomic commits (in dependency order):

1. `feat(live-gateway): add VAD-based turn detection with configurable silence threshold`
2. `feat(live-gateway): add sherpa-onnx LID for per-turn language identification`
3. `feat(live-gateway): add model router (fast-tier vs fallback) with config-driven language map`
4. `feat(live-gateway): add partial/final text event relay from ASR to client WebSocket`
5. `test(e2e): add live ASR routing integration test covering all language routing paths`
6. `chore(docker): add live ASR services to docker-compose with config mounts`
