# Client SDK gaps (future work)

Status: **future, not implemented.** The current `@sap/client-sdk` is capture-only:
`ReliableAudioRecorder` captures audio with durable OPFS/IndexedDB buffering and
delivers framed chunks over WebSocket with HTTP fallback. Callers must already know
the session ID, access token, and gateway/fallback URLs. No other platform features
are exposed by the SDK today.

The items below describe future client capabilities aligned with
[the unified platform design](specs/2026-12-23-unified-platform-design.md). They are
not part of the current work and may change as the server API is built.

## Live session bootstrap and event client

- **Bootstrap/auth flow:** create or resume a live session, select audio policy and
  multichannel layout, and obtain short-lived credentials or token refresh without
  callers assembling raw URLs and tokens.
- **Session event client:** consume server session events (provisional/revised
  transcripts, status, errors, session closure) over the WebSocket, with reconnect
  and resume semantics matching the server's durable session model.
- Existing capture/delivery stays the audio-upload path; it should gain the
  bootstrap/event integration rather than duplicate it.

## Async upload, job, and result client

- **Audio upload client:** upload complete or progressively completed audio objects,
  including checksum/metadata and destination selection where allowed.
- **Job client:** submit a transcription request with policy (model quality, language,
  diarization, speaker matching, destination), then enqueue and inspect jobs.
- **Result client:** fetch canonical transcripts (provisional and final) and revisions,
  with consistent status/provenance handling.

## Speaker snippet upload and management client

- Create speakers by caller-owned external identity, add samples from uploaded or
  existing audio ranges, list samples, and delete speakers or samples.
- Client-side convenience only; consent, tenancy, and authorization of speaker
  identities remain the caller's responsibility, as on the server API.

## Optional on-device transcription drafts

Future, opt-in only, and **requires a future session protocol and design first**.
Server-side draft input (session opt-in, draft ranges validated against uploaded
audio, provenance/status) must exist and be planned before any client local-model
integration.

- Candidate local models: Moonshine or other on-device speech models, chosen per
  platform/device capability; never required.
- When a session opts into client drafts, local drafts may replace the displayed
  server live transcription output.
- Drafts are untrusted annotations from a client source: they never become or
  overwrite final transcripts, and they must never be passed into agent or
  tool-calling input. Agent/tool paths read final server transcripts or wait for
  them.
- Drafts cannot set speaker identity, language, or job state. Final text and timings
  always come from server processing; drafts are at most bounded hints.
- Draft ranges require committed uploaded audio; without it the session cannot
  produce a final transcript.

## Offline and queued behavior

- Existing capture delivery already queues unacked chunks durably (OPFS/IndexedDB,
  service-worker flush) for live audio.
- Future async/upload and snippet clients should queue work locally while offline
  and resume idempotently, using explicit retry/backoff and server conflict/error
  semantics (for example checksum mismatch, expired credentials, or missing audio).
- Local transcription drafts must not create a queued job that claims final output;
  queued commands act on server APIs and remain clearly separate from draft
  annotations.
