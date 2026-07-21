# Client-side reliable audio capture SDK — build spec

This is the **browser client counterpart** to `live-transcription-prd.md` — it's what runs on
the end user's device, captures audio, and reliably delivers it to that system's
`live-gateway` (its WebSocket contract is defined in that document's §7; treat it as fixed
and don't redesign it here). This document does not cover server-side protocol
implementation — the person building this already owns that — but it does specify the
**contract the server side needs to honor** for this SDK's guarantees to hold (§7), plus two
small server-side additions this SDK depends on (§5's fallback ingest endpoint, and §6's
token minting on session creation). As with the other two documents: every "Requirement" is
something to build, every "Assumption" is something to flag back if wrong, and every "Open
question" needs an answer before committing to something hard to reverse.

This design is a from-scratch rebuild of a similar system built previously for other work,
carrying forward what worked (OPFS-backed durability, sequence-indexed chunks, dual-path
upload, service-worker-driven retry) with the reasoning behind each piece made explicit,
since some of it wasn't obviously necessary until traced back to its actual cause.

## 1. Goals

- Audio captured on the client must survive tab crashes, accidental navigation, and
  temporary network loss without data loss, up to the point of an actual device/storage
  wipe.
- Chunks must be delivered to the server in correct order and without duplication, even
  across reconnects and even when two different delivery paths (§4.3) are both used across
  a session's lifetime.
- If the primary live-gateway is unreachable, the client falls back to an independent,
  simpler, self-hosted ingest path rather than blocking or dropping audio.
- Best-effort delivery continues even if the user closes the tab before a session has fully
  synced, on browsers that support it — with an honest, weaker fallback for browsers that
  don't (§4.4).
- Support Opus-encoded capture (the default, for bandwidth and local disk efficiency) and
  raw PCM, correctly, given they have different tolerance for chunk reordering (§4.2).
- Every endpoint this SDK talks to directly is authenticated with a short-lived, minted
  token — no direct-to-server call goes out unauthenticated (§6).
- Expose a small, clean SDK surface to the consuming web app — initialize, start/stop
  capture, and observe delivery state — without the app needing to know about OPFS, workers,
  or the dual-path/retry machinery underneath.

## 2. Non-goals

- Native mobile (iOS/Android) client SDKs — this document is browser/web only. If a native
  client is ever needed, it's a separate build using each platform's native audio-capture and
  networking APIs, not a port of this one.
- The server-side live-transcription system itself — that's `live-transcription-prd.md`.
  This SDK is a client of that system's WebSocket API as already specified there.
- WebTransport (or MoQ) as the primary transport. WebSocket is the primary transport
  decision for this system, made deliberately after evaluating the alternatives. Don't design
  the framing/sequencing in a way that couldn't later support a transport swap, but don't
  build WebTransport support now.
- Local playback, waveform UI, or any other audio-monitoring UX — this SDK's job is capture
  and durable delivery only.
- A local-copy/retention API — MVP always deletes the local OPFS recording once server-side
  persistence is confirmed (§4.1, §4.3). An API for retaining local copies is an explicit
  future addition, not part of this build.

## 3. Why the design looks the way it does

Worth stating plainly, since parts of this look more defensive than a naive implementation
would be, and the reasoning matters for not accidentally simplifying it away later:

- **`MediaRecorder` with timeslicing emits chunks in order** — that's guaranteed by spec for
  a single recorder instance. The sequence-indexing in §4.2 isn't defending against
  `MediaRecorder` misbehaving. It exists because a system with reconnect logic and a
  secondary delivery path (§4.3) *can* legitimately reorder or duplicate delivery at the
  server even when the client-side source was perfectly sequential — a reconnect's in-flight
  tail racing a new connection's head, or a fallback-path chunk and a recovered-primary-path
  chunk arriving with no inherent ordering relationship to each other. The fix belongs at the
  reassembly boundary, not by trusting arrival order.
- **Opus specifically needs strict ordering; raw PCM is much more forgiving.** A
  `MediaRecorder`-produced WebM/Ogg container is stateful — each timesliced blob extends one
  ongoing muxer state (cluster boundaries, cue points) — so out-of-order chunks corrupt the
  container structurally, not just the audio content. Raw PCM frames have no such
  cross-chunk structural dependency; reordering them just needs a final sort by timestamp,
  with no risk of an unparseable file. The framing in §4.2 has to be correct regardless of
  codec, since the SDK should support both, but the failure mode it's protecting against is
  much sharper for Opus.
- **The fallback path (§4.3) targets a different failure mode than reconnect logic does.**
  Reconnects handle "the connection dropped, the server is fine." The fallback path handles
  "the server (or the gateway specifically) isn't reachable at all" — a deploy, a crash, an
  overload. Both are real and distinct; don't conflate them into one retry mechanism.

## 4. Architecture

### 4.1 Capture and local durability layer

- `MediaRecorder` captures audio with timeslicing, encoding to Opus by default (raw PCM
  supported as a mode, per §1).
- A dedicated Web Worker is the **sole writer** to a per-session OPFS file, using
  `FileSystemSyncAccessHandle` for performance — this matches the earlier design and remains
  the right choice; OPFS sync access handles exist specifically to give worker-confined code
  near-native file I/O, which async IndexedDB blob storage can't match for continuous
  append-heavy writes.
- Call `navigator.storage.persist()` at session start to reduce (not eliminate) eviction risk
  under storage pressure. Document clearly, wherever this guarantee is surfaced to the
  consuming app, that OPFS durability is a *local* guarantee — it protects against tab
  crashes and app bugs, not against the user clearing site data or a device wipe before the
  server has acknowledged receipt.
- One OPFS directory per session, containing the append-only chunk log (§4.2) and a small
  companion state file tracking delivery status (§4.3) — keep both in OPFS rather than
  splitting durability across OPFS and IndexedDB; the state file is small and infrequently
  written, so it doesn't need a second storage system.
- **MVP retention**: once every chunk in a session is confirmed durably persisted
  server-side (the same condition that fires `onSyncComplete`, §8), delete that session's
  entire OPFS directory. Don't just prune individual acked chunks and leave the directory
  around — tear the whole thing down once nothing in it is still needed for delivery
  guarantees. A retained-local-copy option is explicitly deferred (§2).

### 4.2 Chunk framing and sequence indexing

Every chunk written to the local log gets a small fixed header before its payload:

```
[ sequence_index: u32 big-endian ][ payload_length: u32 big-endian ][ flags: u8 ][ payload bytes... ]
```

- `sequence_index` is a monotonically incrementing counter assigned at capture time, before
  any network involvement — it's the authoritative order, independent of delivery path or
  arrival order.
- `flags` at minimum distinguishes "audio chunk" from "end-of-stream marker" (the client's
  signal that no further chunks will be produced for this session).
- The server side must treat incoming chunks as **not guaranteed to arrive in order**, and
  reassemble/reorder by `sequence_index` before treating accumulated bytes as valid container
  data — this is the contract in §7, and it's what makes the dual-path design in §4.3 safe.

### 4.3 Dual-path delivery

- **Primary**: the WebSocket connection to `live-gateway`, per `live-transcription-prd.md`,
  authenticated per §6. Chunks are sent as they're captured; the server periodically acks
  back a **watermark** — the highest contiguous `sequence_index` it has durably received —
  rather than acking every chunk individually, to keep ack overhead low. The client prunes
  acked chunks from the local OPFS log once they're behind the watermark.
- **Fallback**: a separate, deliberately minimal, self-hosted HTTP ingest endpoint (§5),
  also authenticated per §6 — not a public cloud object store, to stay consistent with this
  system's airgapped/data-residency posture. A 200 response from the fallback endpoint for a
  given chunk is that chunk's ack.
- **Fallback trigger, configurable, not hardcoded.** Default behavior is a consecutive
  connection-failure count, defaulting to **10** failed connection attempts before switching
  to fallback — but this is a constructor-level config option (§8), not a baked-in constant,
  since the right threshold depends on deployment network conditions the SDK can't know in
  advance. Additionally, accept an optional custom predicate function (`shouldFallback`) the
  consuming app can supply to fully override the default failure-count logic — e.g.
  incorporating latency, specific error codes, or anything else the app has visibility into
  that this SDK doesn't. When provided, it takes precedence over the failure-count default
  entirely, not as an additional condition layered on top.
- While on the fallback path, the client periodically retries the primary connection in the
  background so it can transparently return to primary delivery once the gateway recovers —
  this requires no special handling beyond what's already true: both paths are just alternate
  delivery mechanisms for the same authoritative local OPFS-backed queue, and reassembly by
  `sequence_index` (§4.2, §7) is what makes interleaving between them safe.
- Local durability (§4.1) is achieved at capture time, independent of which delivery path is
  active or whether either is currently reachable — a chunk is safe on the client the moment
  it's written to OPFS, regardless of network state.

### 4.4 Service worker retry tier

A Service Worker owns walking the OPFS-backed queue for un-acked chunks and attempting
delivery via whichever path (§4.3) is currently appropriate. Support is genuinely two-tier by
browser, and the design has to be honest about that rather than assuming one behavior
everywhere:

- **Chromium browsers (Chrome, Edge, Opera, Samsung Internet)**: register Background Sync
  (`registration.sync.register`) so the service worker gets woken to retry delivery even if
  the tab isn't focused, or after the page has been navigated away from.
- **Firefox and Safari (including iOS Safari)**: Background Sync has no support on these
  browsers as of this writing, and there's no indication that's changing — don't build
  against it as if it were universal. The fallback behavior here is: the service worker (or
  the page itself, on activation/load) checks for and attempts to flush any un-acked chunks
  from OPFS whenever the origin is next loaded. This is a weaker guarantee — it won't retry
  while the tab is fully closed — but it composes correctly with §4.1's local durability:
  nothing is lost, delivery simply waits for the next time the app is opened.
- The service worker is a reasonable place to own the primary/fallback path decision and
  backoff logic itself (§4.3), so retry behavior is consistent regardless of which page or
  load triggered it.

## 5. Fallback ingest endpoint (new, minimal, server-side)

A small service, deliberately simpler than `live-gateway`, whose only job is to durably
accept chunks when the primary gateway can't. Specified here because the client's fallback
behavior (§4.3) depends on its contract existing, even though its implementation is the
server owner's to build:

```
POST /v1/fallback-ingest/{session_id}/chunks
  headers: Authorization: Bearer <token>          # required, §6 — same token scheme as
                                                    # the primary WebSocket connection
  body: raw chunk bytes, framed per §4.2 (sequence_index + payload_length + flags + payload)
  -> 200 on durable receipt (this response is the chunk's ack)
  -> 401 on missing/invalid/expired token
```

- Should write into the same shared-volume/session-recording location the primary path
  writes into (per `live-transcription-prd.md` §4.5), so a session that used both paths still
  produces one coherent recording once reassembled by `sequence_index`.
- Deliberately has fewer dependencies than `live-gateway` (no session state machine, no turn
  detection, no model routing) specifically so it's less likely to be down for the same
  reason the primary gateway is. It still requires its own authentication check, precisely
  *because* it's simpler and more exposed — being minimal is not a reason to be unguarded.
- Self-hosted, same deployment posture as everything else in this system — not a public
  cloud endpoint, per §1 and this system's existing data-residency requirements.

## 6. Authentication

Every endpoint this SDK talks to directly — the primary WebSocket and the fallback ingest
endpoint — requires a short-lived, minted token. No unauthenticated path exists to either.
**`live-transcription-prd.md` §15 is the authoritative spec for the token contract** — this
section describes this SDK's client-side behavior around it, not a redefinition of it.

- **Token model**: a short-lived access token (default 2 hours) plus a longer-lived refresh
  token (default 24 hours, both proposed defaults — see the other document's §15.1 and Open
  Questions), minted together by `POST /v1/live-sessions`.
- **Minting**: `POST /v1/live-sessions` returns `access_token`, `access_token_expires_at`,
  `refresh_token`, and `refresh_token_expires_at` alongside `session_id`.
- **Refreshing**: before the current access token expires, the SDK calls
  `POST /v1/auth/refresh` with the refresh token to obtain a new access token, then:
  - sends it over the already-open primary WebSocket as an in-band
    `{ "type": "auth_refresh", "access_token": "..." }` message — never by reconnecting, per
    `live-transcription-prd.md` §15.2.
  - uses it as the `Authorization: Bearer` value on subsequent fallback-endpoint requests
    (§5), since that path is stateless HTTP with no persistent connection to update in-band.
- **Token type**: HMAC-based by default; a JWT is an acceptable alternative if a JWT
  issuance/verification setup already exists elsewhere in the system.
- **Attaching the token, primary WebSocket**: the browser's native `WebSocket` API cannot set
  custom headers on the handshake, so the *initial* access token is passed as a query
  parameter on the `wss://` URL — don't design around a header-based scheme for the initial
  connection. Refreshes after that happen in-band per above, not by re-establishing the
  connection with a new query parameter.
- **Attaching the token, fallback endpoint**: plain HTTP, so `Authorization: Bearer <token>`
  is used directly (§5).

## 7. Server-side reassembly contract this SDK assumes

Whoever implements the server side needs to honor this for the SDK's guarantees to hold:

- Chunks arrive framed per §4.2 and are **not guaranteed to arrive in order** — this applies
  whether they all came via the primary path, all via fallback, or a mix of both across a
  session's lifetime (a reconnect or a fallback/primary switchover mid-session is expected,
  not an edge case).
- Reassembly must sort/reconstruct by `sequence_index` before treating the accumulated bytes
  as valid container data (critical for Opus specifically, per §3).
- The primary path's ack is a watermark (highest contiguous `sequence_index` received), not
  a per-chunk ack — the client relies on this to know what's safe to prune from its local
  log.
- Duplicate `sequence_index` values (possible if a chunk was sent via both paths, e.g. during
  a path switchover race) should be treated as idempotent — keep one copy, don't error.
- Every request must be authenticated per §6; there is no code path where the server accepts
  chunks without a valid token.

## 8. SDK surface

Illustrative shape, not a literal API to copy verbatim — get the underlying behavior right
first, then settle the exact ergonomics:

```js
const recorder = new ReliableAudioRecorder({
  sessionId,                 // from POST /v1/live-sessions, per live-transcription-prd.md §4.1
  authToken,                  // from the same call, per §6
  primaryUrl,                  // live-gateway WebSocket URL
  fallbackUrl,                   // §5 endpoint
  codec: "opus" | "pcm",          // default "opus"
  fallbackFailureThreshold: 10,     // default; consecutive failures before switching to fallback
  shouldFallback: (state) => bool,   // optional custom predicate; overrides the default entirely
                                       // when provided
  onChunkQueued,                       // fired once a chunk is durably in OPFS, before any network attempt
  onChunkAcked,                         // fired once a chunk is behind the watermark/fallback-acked
  onPathChanged,                         // fired when switching between primary and fallback
  onSyncComplete,                         // fired once every captured chunk for the session is acked;
                                            // also the point at which the local OPFS directory for
                                            // this session is deleted, per §4.1
  onError,
});

await recorder.start();
// ... capture proceeds ...
await recorder.stop();   // stops capture; does not necessarily mean fully synced —
                          // resolves once local durability is confirmed, onSyncComplete
                          // fires separately once delivery actually finishes (may be later,
                          // especially on the Firefox/Safari retry path from §4.4)
```

The distinction between `stop()` resolving and `onSyncComplete` firing is deliberate and
should be preserved — conflating "stopped capturing" with "fully delivered" would misrepresent
the guarantee on browsers without Background Sync.

## 9. Browser support / graceful degradation matrix

| Capability | Chromium (Chrome/Edge/Opera/Samsung Internet) | Firefox | Safari (incl. iOS) |
|---|---|---|---|
| OPFS + sync access handles | Supported | Supported | Supported |
| Background Sync (tab-closed retry) | Supported | Not supported | Not supported |
| Fallback: retry on next load | N/A (Background Sync covers it) | Required behavior | Required behavior |

Feature-detect rather than browser-sniff (`'sync' in ServiceWorkerRegistration.prototype` and
similar) so this degrades correctly as support changes, rather than hardcoding today's
browser landscape.

## 10. Suggested build order

1. OPFS local durability layer: capture, worker, sync access handle writes, chunk framing
   from §4.2. Verify by reading a completed session's log back and reconstructing it in
   order — no networking yet.
2. Primary WebSocket delivery, authenticated per §6, with watermark-based ack and local-log
   pruning. Single-path only at this stage.
3. Reconnect-with-backoff on the primary path. Deliberately force a mid-session reconnect in
   testing and verify sequence-indexed reassembly survives it correctly on the server side.
4. The fallback ingest endpoint (§5, authenticated per §6) and the client's configurable
   path-switchover logic (§4.3 — default threshold and the `shouldFallback` override both),
   including the "graduate back to primary" behavior.
5. Full-session cleanup on `onSyncComplete` (§4.1) — verify the OPFS directory is actually
   torn down, not just individually-pruned chunks left behind.
6. Service worker + Background Sync on Chromium, plus the retry-on-next-load fallback for
   Firefox/Safari (§4.4).
7. Validate against the browser matrix in §9, including deliberately testing the degraded
   (no Background Sync) path, not just the Chromium happy path.

## 11. Assumptions (flag back if wrong, don't silently override)

- This SDK targets web/browser clients only, per §2.
- Opus is the default capture codec for bandwidth/local-disk efficiency, with raw PCM
  supported as an explicit alternate mode.
- The fallback ingest endpoint (§5) is self-hosted, matching this system's existing
  data-residency posture — not a public cloud target.
- `sequence_index` as a 4-byte (uint32) counter is carried forward from the prior
  implementation and assumed sufficient — effectively unbounded for any realistic session
  length.
- OPFS durability is treated as "survives the client," not as an absolute guarantee against
  every possible loss scenario (device wipe, manual site-data clear) — see §4.1.
- HMAC-based tokens are the default auth scheme (§6); JWT is an acceptable substitute if
  that infrastructure already exists elsewhere in the system.
- `live-transcription-prd.md` §7 and §15 now specify the token-minting and refresh contract
  this section (§6) consumes — the two documents are kept in sync as of this revision; if
  either changes, update the other to match.

## 12. Resolved design note

- **Token lifetime vs. session length**: resolved via an access/refresh token pair
  (§6) — the WebSocket connection refreshes its access token in-band before expiry rather
  than reconnecting, and a dedicated `POST /v1/auth/refresh` endpoint mints new access tokens
  from the longer-lived refresh token. Full design and reasoning in
  `live-transcription-prd.md` §15.