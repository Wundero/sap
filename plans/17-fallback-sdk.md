# Phase 17: Fallback Ingest + Client SDK

**Goal**: Build the minimal fallback ingest endpoint (simpler than live-gateway) and the browser ReliableAudioRecorder SDK with OPFS durability, dual-path delivery, and service worker background retry.

**Dependencies**: Phase 12 (live-gateway chunk format + session model + shared volume), Phase 16 (auth system — Bearer token validation middleware).

**Estimated time**: 8-10 hours (seven tasks; fallback ingest is the simple one, SDK is the meat).

---

## Architecture (this phase)

```
┌─────────────────────────────────────────────────────────────┐
│  Browser (Client SDK)                                       │
│                                                             │
│  ┌──────────────────┐     ┌──────────────────────┐         │
│  │  MediaRecorder    │     │  Service Worker       │         │
│  │  (capture.ts)     │     │  (sw.ts)              │         │
│  │  timesliced       │     │  Background Sync      │         │
│  │  250ms chunks     │     │  on-load retry        │         │
│  └────────┬─────────┘     │  (Firefox/Safari)     │         │
│           │               └──────────┬───────────┘         │
│           ▼                          │                      │
│  ┌──────────────────────────────────┐│                      │
│  │  OPFS Store (opfs-store.ts)      ││                      │
│  │  Web Worker + SyncAccessHandle   ││                      │
│  │  chunks.bin + state.json         │◀──────────────────────│
│  │  append / getUnacked / prune     │                       │
│  └────────────┬─────────────────────┘                       │
│               │  framed chunks (encodeFrame)                │
│               ▼                                             │
│  ┌──────────────────────────────────┐                      │
│  │  DeliveryManager (delivery.ts)    │                      │
│  │                                  │                       │
│  │  ┌──────────────┐ ┌────────────┐ │                      │
│  │  │ Primary Path  │ │Fallback Path│ │                      │
│  │  │ (WebSocket)   │ │(HTTP POST) │ │                      │
│  │  │ live-gateway  │ │fallback-   │ │                      │
│  │  │               │ │ingest      │ │                      │
│  │  └──────┬───────┘ └─────┬──────┘ │                      │
│  │         │               │         │                      │
│  │    ack events    200 = ack       │                      │
│  └─────────┴───────────────┴────────┘                      │
│            │               │                                │
│  On primary failure: fall back to HTTP ingest               │
│  On primary recovery: transparent switch back               │
│  Both paths feed from same OPFS queue (seq makes it safe)   │
└─────────────────────────────────────────────────────────────┘
                    │                    │
                    ▼                    ▼
        ┌───────────────────┐   ┌──────────────────────────┐
        │  live-gateway      │   │  fallback-ingest          │
        │  (Phase 12)        │   │  (THIS PHASE, Task 1)    │
        │                    │   │                          │
        │  WebSocket chunks  │   │  POST chunks              │
        │  session state     │   │  Bearer auth + reorder    │
        │  turn detection    │   │  write to shared volume   │
        │  ASR routing       │   │  No state machine         │
        │  dual-tee record   │   │  No turn detection        │
        └────────┬──────────┘   │  No ASR routing           │
                 │              └───────────┬──────────────┘
                 │                          │
                 ▼                          ▼
        ┌──────────────────────────────────────────────┐
        │  Shared Volume                                │
        │  /data/audio/live/{session_id}/recording.raw  │
        │  (both live-gateway and fallback-ingest       │
        │   write to the same file — same chunk format, │
        │   sequence_index prevents conflicts)           │
        └──────────────────────────────────────────────┘
```

**Key design decisions:**

1. **Fallback ingest is deliberately simpler than live-gateway.** Fewer dependencies means it's less likely to be down for the same reason. No VAD, no ASR routing, no turn detection, no session state machine. Just: auth, decode frames, reorder, write to disk, ack.

2. **Shared volume is the durability anchor on the server side.** Both live-gateway and fallback-ingest write to the same file using the same chunk format with sequence_index interleaving. The backend recording is correct regardless of which path delivered which chunks.

3. **OPFS is the durability anchor on the client side.** Chunks survive tab crashes, browser restarts, and network outages. The service worker provides an additional delivery tier for Chromium; Firefox/Safari get on-load retry.

4. **Sequence_index makes dual-path delivery safe.** Even if chunks arrive via different paths, the server-side BTreeMap reordering (inherited from Phase 12 recorder logic) assembles them correctly.

---

## Task Dependency Graph

```
Task 1 (fallback ingest endpoint) ──┐
                                     │
Task 2 (OPFS durability + framing) ──┤ parallel (different repos, no code overlap)
                                     │
Task 3 (dual-path delivery) ─────────┤ depends on T2 (needs OPFS + framing types)
                                     │
Task 4 (service worker retry) ───────┤ depends on T2 (needs OPFS store API)
                                     │
Task 5 (public API surface) ─────────┤ depends on T2+T3 (wraps capture + delivery)
                                     │
Task 6 (browser compat matrix) ──────┤ depends on T2+T3+T4+T5 (full SDK surface)
                                     │
Task 7 (E2E full cycle) ─────────────┴── depends on ALL
```

Tasks 1, 2 are parallelizable (fallback-ingest is Rust, SDK is TypeScript — no code overlap).
Tasks 3 and 4 can run semi-parallel (both depend on T2's OPFS types, but don't depend on each other).
Task 5 depends on T2+T3 (needs the internal modules wired together).
Task 6 depends on T2+T3+T4+T5 (Playwright tests exercise the full public API).
Task 7 depends on everything (end-to-end from SDK to server).

---

## Detailed Tasks

### Task 1: Fallback ingest endpoint — chunk reception

- **WHERE**: `services/fallback-ingest/src/main.rs`, `services/fallback-ingest/src/routes.rs`, `services/fallback-ingest/src/recorder.rs`, `services/fallback-ingest/Cargo.toml`
- **HOW** (TDD — write integration test first):
  - Service bootstrap (`main.rs`): axum HTTP server, `/v1/fallback-ingest/{session_id}/chunks` route, health endpoint, shared volume root from env `AUDIO_ROOT` (default `/data/audio`), Redis pool (lightweight — only for token validation via sap-auth middleware).
  - `POST /v1/fallback-ingest/{session_id}/chunks`:
    - **Auth**: Bearer token via sap-auth middleware (Phase 16). Token's `session_id` claim MUST match URL path `{session_id}`. Return 401 on mismatch or invalid token.
    - **Body**: raw chunk bytes framed per `sap-live-core` chunk format. Each frame:
      ```
      [sequence_index: u32 BE][payload_length: u32 BE][flags: u8][payload: bytes]
      ```
      Single frame per POST. No batching in MVP — one POST per chunk keeps the endpoint stateless.
    - **Reorder + write** (`recorder.rs`):
      - Per-session `BTreeMap<u32, Vec<u8>>` (in-memory, not Redis — simple is the point).
      - Insert frame into BTreeMap keyed by `sequence_index`.
      - Flush contiguous runs: iterate from `next_expected` through map keys, write each contiguous payload to shared-volume file `/data/audio/live/{session_id}/recording.raw` using `tokio::fs::OpenOptions` with append mode.
      - Advance `next_expected` cursor past flushed sequences.
      - Duplicate `sequence_index` → idempotent (skip, don't double-write).
      - Return `200 OK` with `{ "ack": true, "watermark": <highest contig seq> }`.
    - No session state machine. No session creation endpoint (sessions are created by live-gateway or the SDK, fallback-ingest just receives chunks). If no file exists yet, create it on first write.
  - `GET /health`: `200 { "status": "ok" }`.
  - **Per-session recorder lifecycle** (`recorder.rs`):
    - `SessionRecorder` struct: `BTreeMap<u32, Vec<u8>>`, `next_expected: u32`, `file_path: PathBuf`, `highest_watermark: u32`.
    - `insert_and_flush(frame)`: parse frame, insert, flush contiguous, return watermark.
    - Lazy-init: create `SessionRecorder` on first chunk for a session. Store in `DashMap<SessionId, SessionRecorder>` behind an `Arc<RwLock<>>` — no global lock, per-session concurrency is rare for fallback path.
    - On process restart: all in-memory BTreeMaps are lost. This is acceptable — the fallback path is for transient unavailability, and chunks will be re-sent from the SDK's OPFS on reconnect. A fresh fallback-ingest process picks up from whatever sequence the SDK sends next.
  - **Cargo.toml**:
    ```toml
    [package]
    name = "fallback-ingest"
    version = "0.1.0"
    edition = "2024"

    [dependencies]
    tokio = { workspace = true, features = ["full"] }
    axum = { workspace = true }
    serde = { workspace = true }
    serde_json = { workspace = true }
    dashmap = "6"
    tower-http = { workspace = true, features = ["cors", "trace"] }
    tracing = { workspace = true }
    tracing-subscriber = { workspace = true }
    anyhow = { workspace = true }
    sap-core = { path = "../../crates/sap-core" }
    sap-live-core = { path = "../../crates/sap-live-core" }
    sap-auth = { path = "../../crates/sap-auth" }
    ```
  - **Tests** (`services/fallback-ingest/tests/integration.rs`):
    - `test_valid_chunk_stored_on_shared_volume` — POST a framed chunk with valid token → 200, verify bytes appended to recording.raw.
    - `test_out_of_order_chunks_reordered` — POST seq 2, then seq 1 → verify file has seq 1 then seq 2 payloads.
    - `test_duplicate_sequence_idempotent` — POST same seq twice → file has payload only once.
    - `test_auth_token_invalid_returns_401` — POST with expired/wrong token → 401.
    - `test_session_id_mismatch_returns_401` — token claims session_id=A but URL path has B → 401.
    - `test_health_endpoint` — GET /health → 200 with status ok.
    - `test_gap_in_sequence_holds_buffer` — POST seq 0, then seq 3 (gap) → only seq 0 flushed, seq 3 held. POST seq 1+2 → all flushed contiguously.
    - `test_multiple_sessions_independent` — POST to session A and session B interleaved → each session's file has correct separate streams.
- **Category**: `unspecified-high` | Skills: [`programming`, `security-review`]
- **Verify**: `cargo test -p fallback-ingest` — 8 integration tests pass; `curl` smoke test with framed chunks.

### Task 2: Client SDK — OPFS local durability layer + chunk framing

- **WHERE**: `packages/sap-client-sdk/src/opfs-store.ts`, `packages/sap-client-sdk/src/capture.ts`, `packages/sap-client-sdk/src/framing.ts`, `packages/sap-client-sdk/package.json`
- **HOW** (TDD with bun test):

  #### Package setup
  - `package.json`:
    ```json
    {
      "name": "@sap/client-sdk",
      "version": "0.1.0",
      "type": "module",
      "main": "./dist/index.js",
      "types": "./dist/index.d.ts",
      "scripts": {
        "test": "bun test",
        "build": "bun build src/index.ts --outdir dist --target browser"
      },
      "devDependencies": {
        "@types/bun": "latest",
        "typescript": "^5.7"
      }
    }
    ```
  - `tsconfig.json`: `strict`, `target: "ES2022"`, `lib: ["ES2022", "DOM", "WebWorker"]`.

  #### `framing.ts` — Chunk frame encode/decode
  - Frame format (match `sap-live-core` crate wire format):
    ```
    Bytes 0-3:   sequence_index (u32, big-endian)
    Bytes 4-7:   payload_length (u32, big-endian)
    Byte  8:     flags (u8)
    Bytes 9+:    payload (payload_length bytes)
    ```
  - Flags (const enum):
    - `0x01` — `FRAME_AUDIO` (audio chunk)
    - `0x02` — `FRAME_EOS` (end of stream)
  - `encodeFrame(sequenceIndex: number, payload: ArrayBuffer, flags: number): ArrayBuffer`
    - Allocate `ArrayBuffer(9 + payload.byteLength)`.
    - Write header via `DataView`: `setUint32(0, sequenceIndex)`, `setUint32(4, payload.byteLength)`, `setUint8(8, flags)`.
    - Copy payload bytes into trailing buffer via `Uint8Array.set`.
    - Return the frame buffer.
  - `decodeFrame(buffer: ArrayBuffer): { sequenceIndex: number; payloadLength: number; flags: number; payload: ArrayBuffer }`
    - Read header via `DataView`.
    - Slice payload from `buffer.slice(9, 9 + payloadLength)`.
    - Return parsed object.
  - `FRAME_HEADER_SIZE = 9` (exported constant).

  #### `opfs-store.ts` — OPFS append-only store
  - Runs in a dedicated Web Worker to keep `FileSystemSyncAccessHandle` operations off the main thread.
  - Worker script: `packages/sap-client-sdk/src/opfs-worker.ts` (inline, bundled).
  - Main-thread API (message-passing proxy in `opfs-store.ts`):
    ```ts
    interface OPFSStore {
      init(sessionId: string): Promise<void>;
      appendChunk(frame: ArrayBuffer): Promise<void>;
      getUnackedChunks(watermark: number): Promise<ArrayBuffer[]>;
      pruneChunks(watermark: number): Promise<void>;
      getState(): Promise<SessionState>;
      updateState(partial: Partial<SessionState>): Promise<void>;
      deleteSession(): Promise<void>;
    }
    ```
  - Worker-side implementation:
    - `init(sessionId)`:
      1. Call `navigator.storage.persist()` to request durable storage.
      2. Get OPFS root via `navigator.storage.getDirectory()`.
      3. Create directory `sap-sessions/{sessionId}/`.
      4. Open `chunks.bin` with `createSyncAccessHandle` (or `createWritable` + close — sync handle preferred for append-heavy workloads).
      5. Create `state.json` if not exists with initial state:
         ```json
         { "highestAckedSequence": -1, "pendingChunks": [], "deliveryPath": "primary" }
         ```
    - `appendChunk(frame)`:
      1. Write frame bytes to end of `chunks.bin` via `SyncAccessHandle.write()`.
      2. Track in state: append to `pendingChunks` array with `{ seq, offset, length }`.
    - `getUnackedChunks(watermark)`:
      1. Read `state.json` for pending chunks with `seq > watermark`.
      2. For each pending chunk: read from `chunks.bin` at `offset` with `length`, return framed bytes.
      3. Return `ArrayBuffer[]`.
    - `pruneChunks(watermark)`:
      1. Update `highestAckedSequence` in state to `watermark`.
      2. Remove pending chunks with `seq <= watermark`.
      3. Option: don't truncate chunks.bin in MVP (the file is small for a single session). Delete the whole file on sync complete instead.
      4. Write updated `state.json`.
    - `deleteSession()`:
      1. Close sync access handle.
      2. `rootDirectory.removeEntry('sap-sessions/{sessionId}', { recursive: true })`.
  - **Fallback for non-OPFS browsers**: If `FileSystemSyncAccessHandle` is unavailable (rare in modern Chromium, absent in Firefox/Safari), fall back to `IndexedDB` for chunk storage. `opfs-store.ts` exports a factory: `createStorage(): OPFSStore` that probes available APIs and returns the best implementation. The interface is the same; the durability guarantee differs (IDB is not sync-write durable on tab crash, but survives browser restart). Document in compat matrix.
  - **Tests** (`packages/sap-client-sdk/tests/framing.test.ts`):
    - `test_encode_decode_roundtrip` — encode frame, decode it, verify all fields match.
    - `test_encode_multiple_flags` — encode with flags 0x01, 0x02, 0x03, verify decode.
    - `test_empty_payload` — encode frame with zero-length payload, decode cleanly.
    - `test_large_payload` — encode frame with 64KB payload, decode matches.
  - **Tests** (`packages/sap-client-sdk/tests/opfs-store.test.ts`):
    - `test_append_and_read_back` — init session, append 3 frames, read unacked chunks, verify count + content.
    - `test_prune_updates_watermark` — append 5 frames, prune with watermark=2, getUnacked returns only seq 3-4.
    - `test_prune_does_not_lose_data` — append frames, prune, getUnacked for remaining frames has correct binary content.
    - `test_delete_session_cleans_up` — append frames, deleteSession, re-init → no leftover files/chunks.
    - `test_multiple_sessions_independent` — init session A + B, append to each, verify isolation.
    - `test_state_persistence_across_worker_restart` — append, re-init same session → state.json re-read, pending chunks preserved.
  - **Capture tests** (`packages/sap-client-sdk/tests/capture.test.ts`):
    - `test_media_recorder_emits_chunks` — mock MediaRecorder, start capture, verify ondataavailable fires with Blob.
    - `test_timeslicing_configurable` — start with timeslice=500ms, verify chunks arrive at roughly that interval.
    - `test_pause_resume` — pause capture, verify no new chunks; resume, verify chunks resume.

- **Category**: `visual-engineering` | Skills: [`frontend`, `programming`]
- **Verify**: `bun test` — all framing (4), OPFS (6), and capture (3) tests pass.

### Task 3: Client SDK — dual-path delivery

- **WHERE**: `packages/sap-client-sdk/src/delivery.ts`, `packages/sap-client-sdk/src/primary-path.ts`, `packages/sap-client-sdk/src/fallback-path.ts`
- **HOW** (TDD):

  #### `primary-path.ts` — WebSocket delivery to live-gateway
  - `PrimaryPath` class:
    - Constructor: `(primaryUrl: string, accessToken: string, onAck: (watermark: number) => void, onError: (err: Error) => void)`
    - `connect()`:
      1. Open WebSocket to `{primaryUrl}/v1/live-sessions/{sessionId}/stream?access_token={accessToken}`.
      2. On open: set internal state to `connected`, start sending queued chunks.
      3. On message: parse JSON. If `{ type: "ack", watermark: N }` → call `onAck(N)`.
      4. On close/error: attempt reconnect with exponential backoff.
      5. On auth expiry (401 from server or token near expiry): call auth refresh callback, update token, reconnect.
    - `sendChunk(frame: ArrayBuffer)`: if connected → send as binary WebSocket frame. If not connected → queue for reconnect.
    - `disconnect()`: close WebSocket cleanly.
    - Backoff: starts at 1s, doubles each retry, capped at 30s. On successful reconnect → reset backoff to 1s.
  - Consecutive failure tracking: increment counter on each failed connect/send. Reset on successful ack.

  #### `fallback-path.ts` — HTTP delivery to fallback-ingest
  - `FallbackPath` class:
    - Constructor: `(fallbackUrl: string, sessionId: string, accessToken: string, onAck: (watermark: number) => void, onError: (err: Error) => void)`
    - `sendChunk(frame: ArrayBuffer)`:
      1. POST to `{fallbackUrl}/v1/fallback-ingest/{sessionId}/chunks`.
      2. Headers: `Authorization: Bearer {accessToken}`, `Content-Type: application/octet-stream`.
      3. Body: raw frame bytes.
      4. On 200: parse `{ ack: true, watermark: N }` → call `onAck(N)`.
      5. On non-2xx: call `onError(err)`, retry with backoff.
    - Retry policy: same exponential backoff as primary (1s start, 30s cap).

  #### `delivery.ts` — DeliveryManager orchestrator
  - `DeliveryManager` class:
    ```ts
    interface DeliveryConfig {
      sessionId: string;
      accessToken: string;
      primaryUrl: string;
      fallbackUrl: string;
      fallbackFailureThreshold: number;  // default 10
      shouldFallback?: (state: FallbackState) => boolean;
      primaryRecoveryIntervalMs: number; // default 30000
      opfsStore: OPFSStore;
      onPathChanged?: (path: DeliveryPath) => void;
      onError?: (error: DeliveryError) => void;
    }

    interface FallbackState {
      consecutiveFailures: number;
      activePath: DeliveryPath;
      pendingChunkCount: number;
      highestAckedSequence: number;
    }

    type DeliveryPath = "primary" | "fallback";
    ```
  - State machine:
    ```
    ┌──────────┐  primary send fails (consecutive < threshold)  ┌──────────────┐
    │ PRIMARY  │────────────────────────────────────────────────▶│   PRIMARY     │
    │ (active) │                                                 │ (reconnecting)│
    └──────────┘                                                 └───────┬──────┘
         ▲                                                               │
         │  reconnect succeeds                                           │ consecutive failures
         │  (reset counter)                                              │ >= threshold
         │                                                               │
         │                                               ┌───────────────▼───────────────┐
         │                                               │          FALLBACK             │
         │                                               │  (active, periodic primary    │
         │                                               │   health check every 30s)     │
         │                                               └───────────────┬───────────────┘
         │                                                               │
         │  primary periodic check succeeds                              │
         └───────────────────────────────────────────────────────────────┘
    ```
  - Core methods:
    - `start()`: Init OPFS store, connect primary path, begin flush loop.
    - `stop()`: Disconnect active path, resolve when local OPFS durability confirmed.
    - `flushLoop()`: Internal loop — poll OPFS for unacked chunks, send via active path. Runs on capture emit events or on a timer (every 100ms when chunks are pending).
    - `onPrimaryAck(watermark)`: Update OPFS watermark via `pruneChunks(watermark)`. Reset consecutive failure counter. If we were on fallback → trigger switch back to primary.
    - `onPrimaryError(err)`: Increment consecutive failures. If `>= fallbackFailureThreshold` OR `shouldFallback?.(state) === true` → switch to fallback path.
    - `onFallbackAck(watermark)`: Same as primary ack (update OPFS state).
    - `onFallbackError(err)`: Retry with backoff. No further fallback tier (fallback-ingest IS the last tier).
    - `switchToFallback()`: Stop primary websocket, start fallback HTTP path, start periodic primary health check timer.
    - `switchToPrimary()`: Start primary websocket connection, stop fallback path. On successful primary connect → all subsequent sends go through primary.
    - `periodicPrimaryCheck()`: Every `primaryRecoveryIntervalMs` while on fallback, attempt a one-shot primary WebSocket connect. If it succeeds → switch to primary. If it fails → stay on fallback, retry next interval.
  - `shouldFallback(state)` custom predicate:
    - If provided, overrides the threshold check entirely.
    - Called on each primary error with current `FallbackState`.
    - Return `true` → switch to fallback immediately.
    - Return `false` → stay on primary, keep retrying.
    - Example: `(state) => state.pendingChunkCount > 50 || state.consecutiveFailures >= 15`.
  - `flushLoop` details:
    - Triggered by: (a) new chunk emitted from capture, (b) ack received (to flush next batch), (c) timer when pending > 0.
    - Reads all unacked chunks from OPFS (batched, not one-at-a-time).
    - Sends each via active path's `sendChunk()`. The active path handles its own queuing/retry.
    - On `stop()`: flush remaining unacked chunks, wait for acks with a deadline (30s), then resolve. Unacked chunks remain in OPFS for next session start.

  #### `DeliveryError` type
  ```ts
  class DeliveryError extends Error {
    constructor(
      message: string,
      public readonly path: DeliveryPath,
      public readonly code: "connect_failed" | "send_failed" | "auth_expired" | "server_error",
      public readonly retryable: boolean,
    ) {
      super(message);
      this.name = "DeliveryError";
    }
  }
  ```

  - **Tests** (`packages/sap-client-sdk/tests/delivery.test.ts`):
    - `test_primary_path_ack_prunes_opfs` — mock WS server sends ack with watermark=5 → verify OPFS store.pruneChunks called with 5.
    - `test_fallback_path_200_acks_chunk` — mock HTTP server returns 200 → verify chunk marked acked.
    - `test_primary_failure_switches_to_fallback_after_threshold` — mock primary with 10 consecutive failures → verify path switches to fallback on 10th.
    - `test_should_fallback_custom_predicate_overrides_threshold` — set `shouldFallback: (s) => s.consecutiveFailures >= 3` → verify switch at 3, not 10.
    - `test_should_fallback_custom_predicate_false_stays_on_primary` — set `shouldFallback: () => false` → verify never switches to fallback.
    - `test_fallback_periodic_primary_check_recovers` — mock primary comes back after 3 checks → verify switch back to primary.
    - `test_fallback_failure_no_further_tier` — mock fallback failing → verify retry with backoff, no further degradation.
    - `test_stop_flushes_remaining_and_resolves` — call stop() with pending chunks → verify OPFS still has unacked chunks (not lost).
    - `test_interleaved_chunks_from_both_paths_safe` — send seq 1 via primary, seq 2 via fallback → both acked, OPFS state consistent.
    - `test_reconnect_backoff_resets_on_success` — primary fails once → 1s wait, reconnects → next failure uses 1s again.
    - `test_auth_expiry_triggers_refresh` — mock 401 from server → verify refresh callback called, new token used on reconnect.

- **Category**: `unspecified-high` | Skills: [`frontend`, `programming`]
- **Verify**: `bun test` — all 11 delivery path tests pass.

### Task 4: Client SDK — Service worker retry tier

- **WHERE**: `packages/sap-client-sdk/src/sw.ts`, `packages/sap-client-sdk/src/sw-register.ts`
- **HOW**:

  #### `sw.ts` — Service worker script
  - Self-contained service worker (bundled separately, not part of main SDK bundle).
  - On `install` event: `self.skipWaiting()`.
  - On `activate` event: `self.clients.claim()`.
  - `sync` event listener (Background Sync, Chromium only):
    ```ts
    self.addEventListener('sync', (event: SyncEvent) => {
      if (event.tag === 'sap-delivery') {
        event.waitUntil(flushUnackedChunks());
      }
    });
    ```
  - `flushUnackedChunks()`:
    1. Open OPFS root, enumerate `sap-sessions/*` directories.
    2. For each session: read `state.json`, get unacked chunks from `chunks.bin`.
    3. Attempt delivery via the active path (primary WS or fallback HTTP, whichever was last active — read from `state.json` `deliveryPath` field).
    4. On successful delivery → update `state.json` watermark.
    5. On failure → chunk stays in OPFS, will be retried on next sync event or page load.
    6. If all chunks delivered for a session → delete session OPFS directory.
  - Feature detection:
    ```ts
    const supportsBackgroundSync = 'sync' in (self as any).registration || 'SyncManager' in self;
    ```
  - If Background Sync is unsupported (Firefox, Safari):
    - On `message` event from main thread: if message type is `'sap-flush'`, run `flushUnackedChunks()`.
    - Main thread triggers `sap-flush` on: (a) page load/activation, (b) tab becomes visible (`visibilitychange`), (c) network comes back online (`online` event).

  #### `sw-register.ts` — Service worker registration
  - `registerServiceWorker(scriptURL: string): Promise<ServiceWorkerRegistration>`:
    1. Check `'serviceWorker' in navigator` — return gracefully if unsupported.
    2. `navigator.serviceWorker.register(scriptURL, { scope: '/' })`.
    3. Wait for activation.
    4. If `'sync' in registration` → `registration.sync.register('sap-delivery')`.
    5. Otherwise → set up message channel and queue `sap-flush` on visibilitychange/online/load.
    6. Return registration.
  - `unregisterServiceWorker()`: clean teardown.

  #### Main-thread integration
  - `packages/sap-client-sdk/src/index.ts` re-exports `registerServiceWorker`.
  - On `ReliableAudioRecorder.start()`: register SW if not already registered.
  - On `ReliableAudioRecorder.stop()`: if SW unsupported (no Background Sync), fire `sap-flush` message immediately + add visibilitychange/online listeners for retry.

  - **Tests** (`packages/sap-client-sdk/tests/sw.test.ts`):
    - `test_background_sync_registered_on_chromium` — mock `registration.sync.register` → verify called with `'sap-delivery'`.
    - `test_no_background_sync_falls_back_to_message_flush` — mock SW without sync → verify `sap-flush` message sent on load.
    - `test_flush_unacked_chunks_delivers_all` — mock OPFS with 3 unacked chunks, mock fallback HTTP success → verify all 3 POSTed, watermark updated.
    - `test_flush_partial_failure_keeps_remaining` — 3 unacked chunks, 2nd POST fails → verify 1st acked, 2nd+3rd still pending.
    - `test_flush_complete_deletes_session_dir` — all chunks acked → verify `deleteSession()` called.
    - `test_sw_lifecycle_install_activate_claim` — mock SW lifecycle → verify `skipWaiting` + `clients.claim`.

- **Category**: `unspecified-high` | Skills: [`frontend`, `programming`]
- **Verify**: `bun test` — all 6 service worker tests pass.

### Task 5: Client SDK — Public API surface

- **WHERE**: `packages/sap-client-sdk/src/index.ts`, `packages/sap-client-sdk/src/types.ts`
- **HOW** (TDD — API contract tests first):

  #### `types.ts` — Public type definitions
  ```ts
  /** Audio codec for MediaRecorder. Default "opus". */
  export type AudioCodec = "opus" | "pcm";

  /** The current delivery path. */
  export type DeliveryPath = "primary" | "fallback";

  /** Snapshot of current recorder state. */
  export interface RecorderState {
    /** Is the recorder actively capturing? */
    capturing: boolean;
    /** Current delivery path. */
    deliveryPath: DeliveryPath;
    /** Number of chunks waiting to be delivered. */
    pendingChunkCount: number;
    /** Highest sequence index that has been acked by the server. */
    highestAckedSequence: number;
    /** Total chunks captured since start. */
    totalChunksCaptured: number;
    /** Total chunks acked since start. */
    totalChunksAcked: number;
    /** Consecutive delivery failures on current path. */
    consecutiveFailures: number;
  }

  /** State passed to the shouldFallback predicate. */
  export interface FallbackState {
    consecutiveFailures: number;
    activePath: DeliveryPath;
    pendingChunkCount: number;
    highestAckedSequence: number;
  }

  /** Configuration for ReliableAudioRecorder. */
  export interface ReliableAudioRecorderConfig {
    /** Session ID from live-gateway. */
    sessionId: string;
    /** Access token for authentication. */
    accessToken: string;
    /** Refresh token for auth renewal. */
    refreshToken: string;
    /** live-gateway WebSocket URL (e.g. "wss://gateway.example.com"). */
    primaryUrl: string;
    /** fallback-ingest HTTP URL (e.g. "https://fallback.example.com"). */
    fallbackUrl: string;
    /** Audio codec. Default "opus". */
    codec?: AudioCodec;
    /** Timeslice interval for MediaRecorder in ms. Default 250. */
    timesliceMs?: number;
    /** Number of consecutive primary failures before switching to fallback. Default 10. */
    fallbackFailureThreshold?: number;
    /** Custom predicate to decide when to fall back. Overrides threshold. */
    shouldFallback?: (state: FallbackState) => boolean;
    /** Interval (ms) for periodic primary health checks while on fallback. Default 30000. */
    primaryRecoveryIntervalMs?: number;
    /** Called when a chunk is queued to OPFS. */
    onChunkQueued?: (sequenceIndex: number) => void;
    /** Called when a chunk is acknowledged by the server. */
    onChunkAcked?: (sequenceIndex: number) => void;
    /** Called when the active delivery path changes. */
    onPathChanged?: (path: DeliveryPath) => void;
    /** Called when all chunks are synced and the session can be deleted. */
    onSyncComplete?: () => void;
    /** Called on non-retryable or repeated errors. */
    onError?: (error: DeliveryError) => void;
  }
  ```

  #### `index.ts` — ReliableAudioRecorder class
  ```ts
  export class ReliableAudioRecorder {
    constructor(config: ReliableAudioRecorderConfig);

    /** Start audio capture and delivery. Resolves when capture begins. */
    start(): Promise<void>;

    /** Stop capture. Resolves when local OPFS durability is confirmed (not when fully synced — onSyncComplete fires separately). */
    stop(): Promise<void>;

    /** Get current recorder state snapshot. */
    getState(): RecorderState;

    /** Pause capture without stopping delivery. Already-captured chunks continue syncing. */
    pause(): void;

    /** Resume capture after pause. */
    resume(): void;

    /** Destroy the recorder, abort any in-flight deliveries. OPFS data is preserved (recoverable on next init). */
    destroy(): void;
  }
  ```
  - `start()`:
    1. Register service worker (non-blocking — fire and forget).
    2. Request microphone permission via `navigator.mediaDevices.getUserMedia({ audio: true })`.
    3. Create `MediaRecorder` with configured mimeType (`audio/webm;codecs=opus` for opus, `audio/webm;codecs=pcm` for PCM).
    4. On `dataavailable` event: encode chunk into frame (`framing.ts`), append to OPFS store, increment sequence counter, fire `onChunkQueued`.
    5. Create `DeliveryManager` with primary + fallback paths.
    6. Start delivery flush loop.
    7. Resolve.
  - `stop()`:
    1. `MediaRecorder.stop()`.
    2. Encode final EOS frame (flag 0x02), append to OPFS.
    3. Flush remaining chunks through DeliveryManager.
    4. `DeliveryManager.stop()` — resolves when all in-flight chunks are sent (or deadline exceeded).
    5. Resolve. `onSyncComplete` may fire later via SW background delivery.
  - `getState()`: return snapshot from internal counters + delivery manager state.
  - `pause()` / `resume()`: `MediaRecorder.pause()` / `MediaRecorder.resume()`. Delivery continues unaffected.
  - `destroy()`: stop capture, abort delivery, close OPFS worker. Do NOT delete OPFS data — chunks are recoverable.

  #### On sync complete lifecycle
  - When `DeliveryManager` detects all chunks acked (highest acked seq == total chunks captured, AND EOS frame acked):
    1. Fire `onSyncComplete` callback.
    2. `OPFSStore.deleteSession()` — clean up session OPFS directory.
    3. Unregister `sap-delivery` sync if registered.
  - This may happen long after `stop()` resolves, especially on Firefox/Safari where delivery waits for next page load.

  - **Tests** (`packages/sap-client-sdk/tests/api.test.ts`):
    - `test_start_stop_lifecycle` — create recorder, start, getState confirms capturing=true, stop, getState confirms capturing=false.
    - `test_pause_resume` — start, pause, verify MediaRecorder paused, resume, verify resumed.
    - `test_chunks_queued_on_capture` — start, mock MediaRecorder emits blob, verify onChunkQueued fired with correct sequence.
    - `test_on_sync_complete_fires_when_all_acked` — start, ack all chunks + EOS, verify onSyncComplete called, OPFS session deleted.
    - `test_on_path_changed_fires_on_switchover` — mock primary failing, verify onPathChanged("fallback") called, mock primary recovering, verify onPathChanged("primary") called.
    - `test_get_state_returns_accurate_snapshot` — verify pendingChunkCount, deliveryPath, consecutiveFailures match internal counters.
    - `test_destroy_preserves_opfs_data` — start, capture some chunks, destroy, re-init same session → verify pending chunks still in OPFS.
    - `test_stop_resolves_before_sync_complete` — start, capture chunks, stop → resolves, but onSyncComplete not yet fired (chunks still unacked). Simulate later ack → onSyncComplete fires.
    - `test_error_callback_on_auth_failure` — start with expired token, mock server returns 401 → verify onError called with auth_expired code.

  #### Build output
  - `bun build src/index.ts --outdir dist --target browser` produces:
    - `dist/index.js` — main SDK bundle.
    - `dist/sw.js` — service worker bundle (separate entry, built from `sw.ts`).
  - Package.json `"exports"` field pointing to both.

- **Category**: `visual-engineering` | Skills: [`frontend`, `programming`]
- **Verify**: `bun test` — all 9 API surface tests pass; `bun build` produces distributable bundles.

### Task 6: Client SDK — Browser compatibility matrix validation

- **WHERE**: `packages/sap-client-sdk/tests/browser/` (Playwright tests)
- **HOW**:

  #### Test infrastructure
  - Playwright config (`playwright.config.ts`):
    - Projects: Chromium, Firefox, WebKit.
    - Web server: serve `packages/sap-client-sdk/tests/browser/fixtures/` as static files that import the SDK bundle.
    - Mock server: Playwright route interception for primary WebSocket + fallback HTTP. Or: a minimal mock server started as a Playwright webServer (Node.js script serving WS + HTTP on a fixed port).

  #### Test matrix (tests that run on all 3 browsers)
  | Test | Chromium | Firefox | WebKit | Notes |
  |---|---|---|---|---|
  | OPFS write + read back | ✅ | ✅ (IDB fallback) | ✅ (IDB fallback) | Firefox/Safari use IndexedDB fallback (no SyncAccessHandle) |
  | chunk frame encode/decode | ✅ | ✅ | ✅ | Pure JS, no browser API dependency |
  | MediaRecorder capture → OPFS append | ✅ | ✅ | ✅ | MediaRecorder support is universal |
  | Dual-path delivery (mock WS + mock HTTP) | ✅ | ✅ | ✅ | WebSocket + fetch are universal |
  | Primary→fallback switchover | ✅ | ✅ | ✅ | Tests DeliveryManager state machine |
  | Background Sync registration | ✅ | N/A | N/A | Chromium only; Firefox/Safari test message-based flush instead |
  | Tab close + reopen → unacked flushed | ✅ | ✅ (on-load) | ✅ (on-load) | Chromium uses Sync; FF/Safari use visibilitychange/online |
  | OPFS dir deleted on sync complete | ✅ | ✅ | ✅ | IDB cleanup for FF/Safari |
  | `navigator.storage.persist()` called | ✅ | ✅ | ✅ | All browsers support storage.persist() |
  | ReliableAudioRecorder full lifecycle | ✅ | ✅ | ✅ | start → capture → stop → getState |

  #### Playwright test implementations
  - `browser/opfs.spec.ts`:
    - `test_opfs_write_read_chromium` — page.evaluate SDK OPFS init + append + read → verify.
    - `test_opfs_idb_fallback_firefox` — same test, but assert it uses IDB path (check state.deliveryPath or internal flag).
    - `test_opfs_idb_fallback_webkit` — same as Firefox.
  - `browser/delivery.spec.ts`:
    - Route intercept: mock WebSocket messages, mock HTTP responses.
    - `test_dual_path_delivery` — start recorder, verify chunks reach mock server.
    - `test_primary_to_fallback_switch` — simulate primary WS close, verify chunks go to fallback HTTP.
    - `test_fallback_to_primary_recovery` — bring primary WS back, verify chunks go back to primary.
  - `browser/sw.spec.ts`:
    - `test_background_sync_registration` (Chromium only) — verify `registration.sync.register` called.
    - `test_on_load_flush_firefox` — close tab, reopen, verify unacked chunks delivered via fallback.
  - `browser/lifecycle.spec.ts`:
    - `test_full_lifecycle` — start → capture 20 chunks → stop → verify onSyncComplete cleanup.
    - `test_tab_crash_recovery` — start → capture 10 chunks → simulate tab crash (page.close) → reopen → verify 10 chunks still in OPFS, delivered.

  #### Compatibility matrix documentation
  - Output: `packages/sap-client-sdk/COMPAT.md` documenting:
    | Feature | Chrome | Firefox | Safari | Notes |
    |---|---|---|---|---|
    | OPFS SyncAccessHandle | ✅ 102+ | ❌ | ❌ | Falls back to IndexedDB |
    | Background Sync | ✅ | ❌ | ❌ | Falls back to message-based flush on visibilitychange/online/load |
    | MediaRecorder | ✅ | ✅ | ✅ | Codec availability varies by platform |
    | WebSocket | ✅ | ✅ | ✅ | |
    | fetch | ✅ | ✅ | ✅ | |
    | Service Worker | ✅ | ✅ | ✅ | Background Sync is the gated feature, not SW itself |
    | storage.persist() | ✅ | ✅ | ✅ | |
    | Offline durability | Sync durable | Restart durable | Restart durable | Tab-crash durability is Chromium-only; all browsers survive browser restart |

- **Category**: `deep` | Skills: [`frontend`, `visual-qa`]
- **Verify**: `bunx playwright test` — all 10+ browser tests pass across Chromium, Firefox, WebKit.

### Task 7: E2E full-cycle live + fallback + SDK integration test

- **WHERE**: `tests/e2e/live_full_cycle.rs` (Rust, extend from Phase 14) + `packages/sap-client-sdk/tests/e2e/sdk-e2e.spec.ts` (Playwright)
- **HOW**:

  #### Step 1: Start full stack
  - Test harness starts: Redis (testcontainers or docker-compose), live-gateway, fallback-ingest.
  - Shared volume: temp directory mounted to both services as `/data/audio`.

  #### Step 2: Rust E2E — server-side ingestion validation
  - `tests/e2e/live_full_cycle.rs` (extend existing):
    - `test_fallback_ingest_chunk_flow`:
      1. Create live session via `POST /v1/live-sessions` → get session_id + access_token.
      2. Frame and POST 10 chunks to fallback-ingest `/v1/fallback-ingest/{session_id}/chunks` with Bearer token.
      3. Verify `recording.raw` on shared volume has all 10 payloads in correct order.
    - `test_fallback_ingest_out_of_order`:
      1. POST chunks in reverse order (seq 9 down to 0).
      2. Verify `recording.raw` has payloads in seq order (0..9).
    - `test_fallback_ingest_duplicate_idempotent`:
      1. POST seq 5, then POST seq 5 again.
      2. Verify payload appears once in recording.
    - `test_fallback_ingest_wrong_session_id_401`:
      1. Create session A, get token for session A.
      2. POST chunk to session B URL with session A token → 401.
    - `test_fallback_ingest_auth_token_expired_401`:
      1. Use an expired token → 401.

  #### Step 3: Playwright E2E — SDK ↔ server integration
  - `packages/sap-client-sdk/tests/e2e/sdk-e2e.spec.ts`:
    - Test harness:
      - Start live-gateway + fallback-ingest as Playwright `webServer` config entries (or pre-started via docker-compose).
      - Page fixture: loads test HTML that imports the SDK bundle and exposes a test harness object on `window`.
    - `test_sdk_primary_path_delivery`:
      1. Page creates ReliableAudioRecorder with live-gateway primary URL.
      2. Start capture → chunks flow to live-gateway WebSocket.
      3. Verify server-side `recording.raw` has chunks.
      4. Stop → sync complete → OPFS dir deleted.
    - `test_sdk_fallback_when_primary_down`:
      1. Start recorder with primary pointing to unreachable URL.
      2. Verify after threshold → `onPathChanged("fallback")` fires.
      3. Chunks arrive at fallback-ingest.
      4. Verify server-side recording on shared volume.
    - `test_sdk_primary_recovery_mid_session`:
      1. Start recorder with primary up → chunks flowing.
      2. Kill primary (stop live-gateway container).
      3. Verify SDK switches to fallback.
      4. Bring primary back up.
      5. Verify SDK switches back to primary (`onPathChanged("primary")`).
    - `test_sdk_disconnect_reconnect`:
      1. Start recorder → primary fails transiently (1-2 failures).
      2. Verify reconnect backoff works, doesn't switch to fallback prematurely.
    - `test_sdk_sync_complete_cleanup`:
      1. Start → capture → stop.
      2. Wait for all chunks acked.
      3. Verify `onSyncComplete` fired.
      4. Verify OPFS session directory deleted.

  #### Step 4: End-to-end assertion checklist
  - [ ] Recording file on shared volume is bit-identical regardless of delivery path.
  - [ ] Chunks delivered out-of-order (via fallback) are correctly reordered in recording.
  - [ ] No data loss across primary→fallback→primary switch cycle.
  - [ ] OPFS cleanup after sync complete.
  - [ ] Auth tokens flow correctly through SDK → primary → fallback paths.
  - [ ] Session ID consistency across all paths.

- **Category**: `deep` | Skills: [`programming`, `debugging`, `frontend`]
- **Verify**: `cargo test -p e2e` (Rust e2e) + `bunx playwright test --config packages/sap-client-sdk/playwright.config.ts --project=e2e` (Playwright e2e) — both suites pass.

---

## Acceptance Criteria

- [ ] Fallback ingest accepts chunks, reorders by sequence_index, writes to shared volume
- [ ] Fallback ingest auth: Bearer token validated, session_id match enforced
- [ ] Fallback ingest: duplicate sequence_index is idempotent
- [ ] Fallback ingest: `/health` returns 200
- [ ] Client SDK: chunk framing encode/decode round-trip correct, matches `sap-live-core` wire format
- [ ] Client SDK: OPFS durability (chunks survive tab crash simulation)
- [ ] Client SDK: IDB fallback for non-Chromium browsers
- [ ] Client SDK: primary WebSocket delivery with watermark-based ack and pruning
- [ ] Client SDK: fallback to HTTP ingest after configurable consecutive failures
- [ ] Client SDK: custom `shouldFallback` predicate supported
- [ ] Client SDK: primary recovery with periodic background health check while on fallback
- [ ] Client SDK: service worker Background Sync (Chromium) + on-load retry (Firefox/Safari)
- [ ] Client SDK: `ReliableAudioRecorder` public API surface complete and tested (start/stop/pause/resume/getState/destroy)
- [ ] Client SDK: `onSyncComplete` fires when all chunks acked, OPFS dir deleted
- [ ] Client SDK: `stop()` resolves on local durability, not on full sync
- [ ] Client SDK: browser compatibility matrix validated via Playwright across Chromium, Firefox, WebKit
- [ ] E2E: full cycle from SDK capture → dual-path delivery → server recording correct
- [ ] E2E: primary→fallback switchover + primary recovery tested
- [ ] E2E: no data loss through any path transition

---

## Commit Strategy

Branch: `phase-17-fallback-sdk`

Atomic commits:

1. `feat(fallback-ingest): add chunk reception endpoint with auth and reordering`
2. `feat(sdk): add OPFS local durability layer with chunk framing`
3. `feat(sdk): add dual-path delivery (WebSocket primary + HTTP fallback)`
4. `feat(sdk): add service worker Background Sync with degraded fallback for non-Chromium`
5. `feat(sdk): add ReliableAudioRecorder public API surface`
6. `test(sdk): add Playwright browser compatibility matrix validation`
7. `test(e2e): add full-cycle live + fallback + SDK integration test`

---

## Service Structure (this phase produces)

```
services/fallback-ingest/
├── Cargo.toml
├── src/
│   ├── main.rs               # axum server bootstrap, shared volume, DashMap of SessionRecorders
│   ├── routes.rs              # POST /v1/fallback-ingest/{session_id}/chunks, GET /health
│   ├── recorder.rs            # SessionRecorder: BTreeMap<u32, Vec<u8>>, flush contiguous to file, watermark tracking
│   └── auth.rs                # sap-auth middleware integration, session_id match validation
└── tests/
    └── integration.rs         # 8 tests: valid chunk, reorder, idempotent, auth, health, gap, multi-session

packages/sap-client-sdk/
├── package.json
├── tsconfig.json
├── playwright.config.ts
├── src/
│   ├── index.ts               # ReliableAudioRecorder public API, re-exports
│   ├── types.ts                # RecorderState, FallbackState, AudioCodec, DeliveryError, config types
│   ├── framing.ts              # encodeFrame, decodeFrame, FRAME_HEADER_SIZE
│   ├── capture.ts              # MediaRecorder wrapper, timeslicing, start/stop/pause/resume
│   ├── opfs-store.ts           # OPFSStore interface + factory (main-thread proxy)
│   ├── opfs-worker.ts          # Web Worker: SyncAccessHandle writes, state.json mgmt
│   ├── delivery.ts             # DeliveryManager: dual-path orchestration, path switchover, periodic primary check
│   ├── primary-path.ts         # PrimaryPath: WebSocket delivery with ack parsing, reconnect backoff
│   ├── fallback-path.ts        # FallbackPath: HTTP POST with retry, ack parsing
│   ├── sw.ts                   # Service worker script: Background Sync + message-based flush
│   └── sw-register.ts          # registerServiceWorker, unregisterServiceWorker
├── tests/
│   ├── framing.test.ts         # 4 tests
│   ├── opfs-store.test.ts      # 6 tests
│   ├── capture.test.ts         # 3 tests
│   ├── delivery.test.ts        # 11 tests
│   ├── sw.test.ts              # 6 tests
│   ├── api.test.ts             # 9 tests
│   ├── browser/                # Playwright browser matrix tests
│   │   ├── opfs.spec.ts
│   │   ├── delivery.spec.ts
│   │   ├── sw.spec.ts
│   │   └── lifecycle.spec.ts
│   └── e2e/
│       └── sdk-e2e.spec.ts     # Playwright E2E against real services
└── COMPAT.md                   # Browser compatibility matrix (auto-generated from test results)

tests/e2e/
└── live_full_cycle.rs          # EXTEND: add fallback-ingest + SDK integration tests
```

---

## Key Design Decisions Rationale

### Why BTreeMap in-memory in fallback-ingest instead of Redis?
Redis adds a dependency that can fail for the same reason as the live-gateway (network partition affecting Redis). fallback-ingest's entire value proposition is surviving infrastructure failures. In-memory BTreeMap means a fallback-ingest process restart loses reorder state, but that's acceptable: the SDK retries undelivered chunks from OPFS, and fresh chunks start arriving with whatever sequence index is next.

### Why DashMap + per-session RwLock instead of global lock?
Fallback ingest handles multiple sessions concurrently. A global lock on the BTreeMap would serialize all writes. DashMap provides sharded concurrent access to the session map; per-session RwLock means writes within a session are serialized (correct — chunk ordering matters) but writes across sessions proceed in parallel.

### Why single chunk per POST instead of batch?
Keeps the endpoint stateless and simple. Batching would require parsing a multi-frame body, partial success semantics, and response format complexity. Single chunk per POST is trivially retryable, trivially idempotent, and matches the live-gateway's per-chunk delivery model. The overhead of N HTTP requests for N chunks is acceptable for the fallback path (which is already degraded).

### Why sync complete deletes OPFS instead of keeping history?
Per PRD client-sdk §4.1: MVP retention is "none after sync complete." The chunks have been delivered to the server and durably stored on shared volume. Keeping them in OPFS serves no purpose after delivery. Future phases may add configurable retention windows.

### Why Background Sync AND message-based flush?
Background Sync gives Chromium users the strongest guarantee: delivery even with the browser closed. The message-based flush gives Firefox/Safari users the next-best guarantee: delivery on next page open. Both are layers on top of the same OPFS durability — nothing is lost in any browser. The degradation is only in timing, not data safety.
