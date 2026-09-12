# API Reference

The SAP system exposes four HTTP/WebSocket surfaces, one per gateway service:

| Service | Default port | Purpose |
|---|---|---|
| `gateway` | `3000` | Async (batch) transcription, V2 schema |
| `live-gateway` | `8090` | Live sessions, multi-stream WebSocket ASR |
| `tts-gateway` | `3120` | Streaming text-to-speech |
| `voice-agent-gateway` | `8091` | Wake-word voice agent conversations |

Each gateway also serves `GET /health` as a liveness probe. Unless noted otherwise,
request and response bodies are JSON (`Content-Type: application/json`), and error
bodies are `{ "error": "<message>" }`.

---

## 1. Async transcription (V2)

### Endpoints

| Method | Path | Description |
|---|---|---|
| `POST` | `/v1/transcriptions` | Submit audio for transcription |
| `GET` | `/v1/transcriptions/{job_id}` | Get job status or final result |
| `GET` | `/health` | Liveness probe (`{"status":"ok"}`) |

### `POST /v1/transcriptions`

Submit audio. `multipart/form-data` with two fields:

| Field | Type | Required | Description |
|---|---|---|---|
| `audio` | file | yes | Audio bytes (WAV, 16 kHz 16-bit PCM; see note below) |
| `request` | JSON string | yes | A JSON-encoded [`TranscriptionRequest`](#transcriptionrequest-v2) |

```bash
curl -X POST http://localhost:3000/v1/transcriptions \
  -F "audio=@sample.wav" \
  -F 'request={"audio_path":"x","webhook_url":null}'
```

The gateway holds the HTTP connection up to `max_http_wait_seconds` (default 120). If
the job completes within that window the response is the full result on a `200`;
otherwise the connection is released with `202` and the result is retrievable via
`GET /v1/transcriptions/{job_id}`. If `max_http_wait_seconds` is `0`, the connection is
never held and submission always returns `202`.

> **Note on `audio_path`**: the `request` object's `audio_path` field is required by the
> schema but is **overwritten** by the gateway with the actual stored path. Clients
> should send any placeholder string (for example `"x"`).

#### Responses

**`200 OK`** - job completed within the hold window. Body is the full
[`TranscriptResult`](#transcriptresult).

**`202 Accepted`** - job accepted and enqueued, result not yet ready (or the gateway is
configured not to hold connections):

```json
{ "job_id": "d0d0e3c4-…", "status": "pending" }
```

**`400 Bad Request`** - see the error table below.

**`500 Internal Server Error`** - filesystem or Redis failure.

#### Error table

| Status | Condition | Body |
|---|---|---|
| `400` | Missing `audio` field | `{ "error": "missing 'audio' field" }` |
| `400` | Missing `request` field | `{ "error": "missing 'request' field" }` |
| `400` | Unreadable multipart field | `{ "error": "failed to read … field: …" }` |
| `400` | Invalid `request` JSON | `{ "error": "invalid request JSON: …" }` |
| `400` | `num_speakers` with no bounds (`{min:null,max:null}`) | `{ "error": "invalid request: num_speakers with no bounds" }` |
| `400` | `num_speakers.min > num_speakers.max` | `{ "error": "invalid request: num_speakers min (N) exceeds max (M)" }` |
| `400` | Unknown `mode` | `{ "error": "unknown mode: … (accepted modes: pharmaceutical, legal)" }` |
| `400` | Invalid `webhook_url` (SSRF check) | `{ "error": "invalid webhook_url: …" }` |
| `500` | Directory/audio write or Redis failure | `{ "error": "…" }` |

### `GET /v1/transcriptions/{job_id}`

**`200 OK`** - job complete. Body is [`TranscriptResult`](#transcriptresult).

**`202 Accepted`** - job still in progress. Body carries the current pipeline stage:

```json
{ "job_id": "d0d0e3c4-…", "status": "transcribing" }
```

`status` is one of `pending`, `preprocessing`, `diarizing`, `transcribing`, `aligning`,
`escalating`, `labeling`, `finalizing`, `completed`, `failed`.

**`404 Not Found`** - unknown job. Body `{ "error": "job not found" }`.

**`500 Internal Server Error`** - Redis error. Body `{ "error": "redis error: …" }`.

### `GET /health`

**`200 OK`** - `{ "status": "ok" }`.

---

### `TranscriptionRequest` (V2)

The JSON schema of the `request` field. Two fields are required: `audio_path` (overwritten
by the gateway) and `webhook_url` (must be present, may be `null`). Every other field is
optional and defaults as listed.

```json
{
  "audio_path": "x",
  "num_speakers": { "min": 2, "max": 4 },
  "keyterms": ["AGI", { "keys": ["CBT", "see BT"] }],
  "language": "en",
  "webhook_url": "https://example.com/hook",
  "escalation_width": 2,
  "escalation_threshold": 0.15,
  "snr_threshold": 8.0,
  "qa_flag_threshold": 0.9,
  "speaker_source": { "type": "in_cluster", "ids": ["spk-1"] },
  "prompt": "A medical review meeting.",
  "find_replace": [
    { "key": "CBT", "value": "cognitive behavioural therapy", "replace": true, "keys": ["see BT"] }
  ],
  "mode": "pharmaceutical",
  "filter_filler_words": true,
  "speaker_labels": { "spk_0": "Clinician", "spk_1": "Patient" },
  "replace_labels_in_transcript": true,
  "channel_speakers": [
    { "speaker_source": null, "num_speakers": { "min": null, "max": 3 }, "speaker_labels": null }
  ]
}
```

| Field | Type | Default | Description |
|---|---|---|---|
| `audio_path` | string | *required* | Placeholder; overwritten by gateway with the stored path |
| `num_speakers` | object \| null | null | Speaker-count bounds, `{ "min": int\|null, "max": int\|null }`. The legacy V1 integer form is rejected |
| `keyterms` | (string \| object)[] \| null | null | Domain terms that bias ASR output. Each entry is a plain string or an alternate-spelling group `{ "keys": […] }` |
| `language` | string \| null | null | Language hint |
| `webhook_url` | string \| null | *required (may be null)* | Deliver result here on completion; validated against SSRF |
| `escalation_width` | 0 \| 1 \| 2 \| null | 0 | 0=primary only, 1=confidence-select secondary, 2=ROVER tertiary merge |
| `escalation_threshold` | float \| null | 0.05 | Agreement score below which a segment escalates |
| `snr_threshold` | float \| null | null | Minimum SNR (dB) for transcription |
| `qa_flag_threshold` | float \| null | 0.70 | Score below which a segment is flagged for review |
| `speaker_source` | object \| null | null | Speaker-labeling source; see below |
| `prompt` | string \| null | null | Scene-setting context fed to the primary ASR model. When a premade `mode` is also present, `prompt` fully replaces the mode's prompt |
| `find_replace` | object[] \| null | null | Post-processing directives; see below |
| `mode` | string \| null | null | Premade mode name. Plain string validated at the gateway against `"pharmaceutical"` \| `"legal"` (not an enum) |
| `filter_filler_words` | bool | false | Remove filler words ("um", "uh", …) from the final transcript |
| `speaker_labels` | object \| null | null | Map keyed by enrollment `user_id` (cluster id) to display name |
| `replace_labels_in_transcript` | bool | true | Rewrite spoken candidate names to their resolved label |
| `channel_speakers` | object[] \| null | null | Per-channel speaker config; array index equals channel number |

#### `num_speakers`

The V1 plain-integer `num_speakers` is intentionally **not** accepted. Send the object
form `{ "min": int|null, "max": int|null }`. `min: null` means no lower bound; `max: null`
means auto-detect. Supplying no bounds at all (`{ "min": null, "max": null }`) is a `400`.

#### `keyterms`

Each entry is one of:

```json
"AGI"
{ "keys": ["CBT", "see BT"] }
```

A plain string is a single canonical spelling. A `{ "keys": […] }` group biases every
variant spelling toward one canonical output (the longest variant). Any other shape is a
deserialization error.

#### `find_replace`

Each entry applies a post-processing rewrite:

| Field | Type | Default | Description |
|---|---|---|---|
| `key` | string | *required* | Canonical term to detect |
| `value` | string | *required* | Replacement/display text |
| `replace` | bool | false | `true` rewrites matched spans to `value`; `false` only records the match for the `keyterms` annotation |
| `keys` | string[] \| null | null | Alternate spellings of `key` that also match |

#### `speaker_source` (tagged union)

Discriminated by `type`:

```json
{ "type": "in_cluster", "ids": ["spk-1"], "enrollment_confidence_floor": 0.9, "enrollment_sample_cap": 20 }
{ "type": "external_api", "user_ids": ["u1"], "api_base_url": "https://snippets.example.com" }
{ "type": "external_postgres", "user_ids": ["u1"], "postgres_url": "postgres://host/db",
  "table_name": "speakers", "user_id_column": "user_id", "audio_snippet_column": "audio_snippet" }
```

When `speaker_source` is absent the speaker-label worker is a passthrough (unlabeled
`SPEAKER_00` clusters), or count-only when `num_speakers` is set.

#### `channel_speakers`

For multi-channel audio. Array index equals the channel number. Each element mirrors the
top-level speaker knobs; a present value takes precedence over the top-level config for
that channel:

| Field | Type | Description |
|---|---|---|
| `speaker_source` | object \| null | Per-channel labeling source |
| `num_speakers` | object \| null | Per-channel `{min,max}` bounds |
| `speaker_labels` | object \| null | Per-channel id-to-label map |

---

### `TranscriptResult`

Returned on `200` (held connection, `GET`, or webhook):

```json
{
  "job_id": "d0d0e3c4-…",
  "segments": [
    {
      "start": 0.0,
      "end": 2.5,
      "speaker": { "cluster_id": "spk_0", "label": "Alice", "confidence": 0.97 },
      "language": "en",
      "text": "Hello world",
      "confidence": 0.99,
      "snr": 12.5,
      "escalated": true,
      "escalation_failed": false,
      "agreement_score": 0.85,
      "flagged_for_review": false,
      "hypotheses": [
        { "model": "whisper-large", "text": "Hello world", "confidence": 0.99 }
      ],
      "contested_spans": [
        { "start_word": 0, "end_word": 1, "text": "Hello world", "margin": 0.45 }
      ],
      "channel": 0,
      "keyterms": [
        { "key": "CBT", "value": "cognitive behavioural therapy", "start_index": 0,
          "end_index": 11, "confidence": 1.0, "replaced": true }
      ]
    }
  ],
  "dominant_language": "en",
  "duration_seconds": 2.5,
  "completed_at": "2026-09-03T00:00:00Z"
}
```

| Field | Type | Description |
|---|---|---|
| `job_id` | string | Job identifier (UUID) |
| `segments` | object[] | See [`Segment`](#segment-v2) |
| `dominant_language` | string \| null | Dominant language across segments, or null when unknown |
| `duration_seconds` | float | Audio duration in seconds |
| `completed_at` | string | RFC3339 completion timestamp |

### `Segment` (V2)

| Field | Type | Description |
|---|---|---|
| `start`, `end` | float | Segment bounds in seconds |
| `speaker` | object | `cluster_id` (string), `label` (string\|null), `confidence` (float\|null) |
| `language` | string | Detected language code |
| `text` | string | Transcript text |
| `confidence` | float | ASR confidence (0 to 1) |
| `snr` | float \| null | Signal-to-noise ratio in dB |
| `escalated` | bool | Whether the segment was re-transcribed |
| `escalation_failed` | bool | Whether escalation was attempted but the secondary model was unavailable |
| `agreement_score` | float \| null | QA agreement score |
| `flagged_for_review` | bool | Whether QA flagged the segment |
| `hypotheses` | object[] \| null | Per-model hypotheses (`model`, `text`, `confidence`) |
| `contested_spans` | object[] \| null | 3-way ROVER QA spans (`start_word`, `end_word`, `text`, `margin`) |
| `channel` | int \| omitted | Zero-based source channel. Omitted for single-channel audio |
| `keyterms` | object[] \| omitted | Detected keyterm/find-replace matches; see below. Absent when there are no matches |

The keyterm annotation field is named **`keyterms`** (not `keyterm_hits`). Each element:

| Field | Type | Description |
|---|---|---|
| `key` | string | Canonical keyterm text that matched |
| `value` | string | Display/replacement value |
| `start_index` | int | Start offset within the segment text |
| `end_index` | int | End offset within the segment text |
| `confidence` | float | Detection confidence (`1.0` for exact literal matches) |
| `replaced` | bool | True when the matched text was rewritten to `value` |

`label` is populated only when `speaker_source` was set; `cluster_id` is always present.

### Webhook payload

`finalize` POSTs the [`TranscriptResult`](#transcriptresult) JSON to `webhook_url` with
`Content-Type: application/json`. Delivery is best-effort: failures are logged and the job
is still considered complete (the result remains retrievable via `GET`).

For deeper protocol detail on the V2 feature set (keyterms, prompt, find-replace, modes,
multi-channel diarization, filler filtration), see
[docs/transcription-v2.md](transcription-v2.md).

---

## 2. Live sessions and multi-stream

### Endpoints

| Method | Path | Description |
|---|---|---|
| `POST` | `/v1/live-sessions` | Create a live session, mint tokens |
| `GET` | `/v1/live-sessions/{session_id}` | Session metadata |
| `GET` | `/v1/live-sessions/{session_id}/stream` | WebSocket upgrade for chunked audio |
| `POST` | `/v1/live-sessions/{session_id}/submit-for-processing` | Hand session recording to the async pipeline (Bearer) |
| `POST` | `/v1/auth/refresh` | Mint a new access token from a refresh token |
| `GET` | `/health` | Liveness probe with ASR subsystem status |

Base URL defaults to `http://<host>:8090`.

### `POST /v1/live-sessions`

Create a session and mint an access + refresh token pair.

```json
{
  "rolling_correction": {
    "enabled": true,
    "mode": "window_lifetime",
    "window_lifetime_seconds": 30
  },
  "progressive_offline_quality": false
}
```

| Field | Type | Default | Description |
|---|---|---|---|
| `rolling_correction` | object | `{ "enabled": false, … }` | Rolling correction config; see below |
| `progressive_offline_quality` | bool | false | Offline-quality progressive delivery. Mutually exclusive with `rolling_correction.enabled = true` |

`rolling_correction` fields:

| Field | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | false | Whether rolling correction is enabled |
| `mode` | `"window_lifetime"` \| `"turn_count"` | null | Required when `enabled` is true |
| `window_lifetime_seconds` | int \| null | null | For `window_lifetime`: sliding window in `[15, 900]` |
| `turn_count` | int \| null | null | For `turn_count`: fixed turn count in `[5, 50]` |

#### Response

**`201 Created`**:

```json
{
  "session_id": "1f2a…",
  "access_token": "sap_at_v1.…",
  "access_token_expires_at": "2026-09-03T02:00:00Z",
  "refresh_token": "sap_rt_v1.…",
  "refresh_token_expires_at": "2026-09-04T00:00:00Z"
}
```

| Field | Type | Description |
|---|---|---|
| `session_id` | string | Newly minted session UUID |
| `access_token` | string | Use as the WebSocket `access_token` query param |
| `access_token_expires_at` | string | RFC3339 expiry |
| `refresh_token` | string | For `POST /v1/auth/refresh` |
| `refresh_token_expires_at` | string | RFC3339 expiry |

#### Error table

| Status | Condition | Body |
|---|---|---|
| `400` | Invalid rolling-correction config (missing mode, out-of-range, mutually exclusive fields) | `{ "error": "<message>" }` |
| `400` | `progressive_offline_quality` and `rolling_correction.enabled` both set | `{ "error": "progressive_offline_quality and rolling_correction are mutually exclusive" }` |
| `500` | Token mint or session store failure | `{ "error": "token_mint_failed" }` / `{ "error": "session_store_failed" }` |

### `GET /v1/live-sessions/{session_id}`

**`200 OK`**:

```json
{
  "session_id": "1f2a…",
  "state": "open",
  "created_at": "2026-09-03T00:00:00Z",
  "recording_size_bytes": 640000
}
```

`state` is one of `open`, `closed`, `awaiting_close_and_process`, `submitted`, `expired`.
`recording_size_bytes` is omitted when no recording exists.

**`404 Not Found`** - `{ "error": "session_not_found" }`.

**`500 Internal Server Error`** - `{ "error": "redis_error" }`.

### `GET /v1/live-sessions/{session_id}/stream` (WebSocket)

Upgrade endpoint. Authenticate with the access token as a query parameter:

```
/v1/live-sessions/{session_id}/stream?access_token=<access_token>
```

Before upgrade the gateway validates the token (HMAC + session id cross-check). Rejections
are HTTP (no upgrade): `401` for a missing/bad/mismatched token, `404` for an unknown
session.

#### Chunk framing (client to server)

Clients send binary WebSocket frames. Each frame may contain one or more complete
`ChunkFrame`s; the gateway buffers partial frames across messages. Wire format:

```text
[sequence_index: u32 BE][payload_length: u32 BE][flags: u8][channel_index: u8?][payload: bytes…]
```

| Offset | Size | Field | Description |
|---|---|---|---|
| 0 | 4 | `sequence_index` | Monotonic per-connection sequence, big-endian |
| 4 | 4 | `payload_length` | Payload byte length (excludes the channel byte) |
| 8 | 1 | `flags` | Bit flags; see below |
| 9 | 1 | `channel_index` | Present only when flag `0x04` is set; otherwise the frame is a V1 frame and defaults to channel `0` |

Flags:

| Flag | Value | Meaning |
|---|---|---|
| `FLAG_AUDIO_CHUNK` | `0x01` | Frame carries audio payload |
| `FLAG_END_OF_STREAM` | `0x02` | Final chunk (end of stream) |
| `FLAG_HAS_CHANNEL` | `0x04` | A `channel_index` byte follows the flags byte |

The fixed V1 header is 9 bytes; with the channel byte it is 10 bytes.

#### Events (server to client)

All events are JSON text frames discriminated by a `type` field. Timeline-scoped events
carry both `stream_id` (server-assigned per connection) and `channel` (zero-based channel
index within the stream); connection-scoped events carry `stream_id` only.

| Event | Attributes | Description |
|---|---|---|
| `stream_ack` | `stream_id`, `watermark` | Sent immediately on accept, carrying the server-assigned `stream_id` (no `channel`) |
| `turn_start` | `stream_id`, `channel`, `language`, `confidence`, `ts` | A new turn started; `language`/`confidence` are null when LID failed |
| `partial_text` | `stream_id`, `channel`, `text`, `ts`, `word_refs?` | Interim transcription text |
| `final_text` | `stream_id`, `channel`, `text`, `ts`, `word_refs?` | Final transcription text for a segment |
| `turn_end` | `stream_id`, `channel`, `ts` | The current turn ended |
| `correction` | `stream_id`, `channel`, `window?`, `spans` | Rolling-correction spans for finalized text |
| `ack` | `stream_id`, `channel`, `watermark` | Highest contiguous sequence index acknowledged for the channel |

`word_refs` entries are `{ "word", "start", "end", "confidence" }`. `correction.spans`
entries are `{ "start_char", "end_char", "old_text", "new_text" }`; `window` is
`{ "start_ts", "end_ts" }`.

Two additional ad-hoc messages are sent outside the typed event enum:

| Message | Description |
|---|---|
| `{ "type": "token_expiring", "expires_in_seconds": 300 }` | Sent when the access token is within 300 seconds of expiry |
| `{ "type": "auth_refresh_error", "reason": "<…>" }` | Sent when an in-band `auth_refresh` is rejected |

#### Client to server

Clients send binary chunk frames (above) and a text message to refresh the access token:

```json
{ "type": "auth_refresh", "access_token": "<new_token>" }
```

On success the server sends nothing; on failure it sends `auth_refresh_error` (with a
`reason` such as `invalid_token`, `token_expired`, `session_id_mismatch`, or
`rate_limited`). A rejected refresh never disconnects the client.

For the full event table and protocol detail, see [docs/live-api.md](live-api.md).

### `POST /v1/live-sessions/{session_id}/submit-for-processing`

Hand the session recording to the async pipeline. Requires a Bearer access token whose
session id matches the path (`Authorization: Bearer <access_token>`).

Request body mirrors the V1 transcription request (no `audio_path`, which comes from the
recording):

```json
{
  "num_speakers": 2,
  "keyterms": ["meeting"],
  "language": "en",
  "webhook_url": "https://example.com/hook",
  "escalation_width": 1,
  "escalation_threshold": 0.05,
  "snr_threshold": 8.0,
  "qa_flag_threshold": 0.7,
  "speaker_source": { "type": "in_cluster", "ids": ["spk-1"] }
}
```

Note `num_speakers` here is a plain integer and `keyterms` a plain string array; the
handoff stays V1-shaped and does not accept the V2 `{min,max}` object, `prompt`, `mode`,
or `find_replace` fields.

#### Responses (state-dependent)

| Status | Body | Meaning |
|---|---|---|
| `202` | `{ "job_id": "…", "status": "queued_at_close" }` | Open session: job pre-allocated, fires on close |
| `202` | `{ "job_id": "…", "status": "queued_immediate" }` | Closed session: job enqueued immediately |
| `200` | `{ "job_id": "…", "status": "queued_at_close" }` | Already awaiting close-and-process (idempotent) |
| `200` | `{ "job_id": "…", "status": "submitted" }` | Already submitted (idempotent) |
| `404` | `{ "error": "session_not_found" }` | Session never existed |
| `410` | `{ "error": "session_expired" }` | Session expired |
| `422` | `{ "error": "recording_missing" }` | Closed session with no recording |

#### Error table

| Status | Condition | Body |
|---|---|---|
| `400` | Invalid `webhook_url` (SSRF check) | `{ "error": "invalid webhook_url: …" }` |
| `401` | Missing/expired Bearer token, or token session id mismatch | `{ "error": "unauthorized", "reason": "session_id_mismatch" }` |
| `404` | Unknown session | `{ "error": "session_not_found" }` |
| `410` | Session expired | `{ "error": "session_expired" }` |
| `422` | Recording missing | `{ "error": "recording_missing" }` |
| `500` | Internal failure | `{ "error": "submit_failed" }` |

### `POST /v1/auth/refresh`

Mint a fresh access token from a refresh token. Not protected by the auth layer; the
refresh token itself is the credential.

```json
{ "refresh_token": "sap_rt_v1.…" }
```

**`200 OK`**:

```json
{ "access_token": "sap_at_v1.…", "access_token_expires_at": "2026-09-03T02:00:00Z" }
```

**`401 Unauthorized`** - invalid, expired, or malformed refresh token:
`{ "error": "invalid_refresh_token", "reason": "invalid_refresh_token" }`.

**`500 Internal Server Error`** - `{ "error": "internal_error" }`.

### `GET /health`

**`200 OK`** with ASR subsystem status:

```json
{ "status": "ok", "vad": "…", "lid": "…", "router": "…" }
```

---

## 3. Text-to-speech

### Endpoints

| Method | Path | Description |
|---|---|---|
| `POST` | `/v1/tts/stream` | Synthesize speech from text |
| `POST` | `/v1/tts/stream/{tts_request_id}/cancel` | Cancel an in-flight synthesis |
| `GET` | `/health` | Liveness probe (`{"status":"ok"}`) |

Base URL defaults to `http://<host>:3120`.

### `POST /v1/tts/stream`

```json
{ "text": "Hello, how are you today?", "language": "en", "voice": "agent-default", "conversation_id": null }
```

| Field | Type | Required | Description |
|---|---|---|---|
| `text` | string | yes | Text to synthesize |
| `language` | string | no | Language override; skips detection when present. Normalized (e.g. `en-US` → `en`) |
| `voice` | string | yes | Preset voice id from the voice catalog |
| `conversation_id` | string | no | Attach delivery to a conversation's client stream |

Unknown fields are rejected at the boundary (`deny_unknown_fields`), notably
`reference_audio`, which would otherwise enable voice cloning (an explicit non-goal).

Language resolution: an explicit `language` override wins (normalized to its primary
subtag, with finetune tags like `pt-br` preserved). When absent, the gateway detects the
language from the text script and stopwords. Detection failures are a `400`.

Tier routing: primary-tier languages are `en, zh, ja, ko, de, fr, ru, pt, es, it`; the
fallback tier additionally covers `ar, da, el, fi, he, hi, ms, nl, no, pl, sv, sw, tr`.
Languages in neither tier are rejected.

#### Responses

**Standalone (`conversation_id` absent) - `202 Accepted`** with
`Content-Type: audio/wav` and header `x-tts-request-id: <uuid>`. The synthesized audio
streams as the chunked response body; the request id arrives in the status line and
headers before the body streams.

**Conversation-attached (`conversation_id` present) - `202 Accepted`** with JSON body:

```json
{ "tts_request_id": "b7f3…" }
```

Audio is relayed to the conversation's client stream in the background.

#### Error table

| Status | Condition | Body |
|---|---|---|
| `400` | Empty `text` | `{ "error": "text must not be empty" }` |
| `400` | Undetectable language | `{ "error": "could not determine language" }` |
| `400` | Unsupported language | `{ "error": "language not supported by either configured model: …" }` |
| `400` | Unknown voice id | `{ "error": "unknown voice id: …" }` |
| `422` | Unknown field or malformed JSON body (including `reference_audio`) | axum JSON rejection |
| `502` | Upstream synthesis service failed | `{ "error": "upstream synthesis failed: …" }` |
| `503` | Conversation delivery unavailable (no Redis) | `{ "error": "conversation delivery unavailable" }` |

### `POST /v1/tts/stream/{tts_request_id}/cancel`

**`200 OK`** - `{ "status": "cancelled" }`.

**`404 Not Found`** - `{ "error": "unknown tts_request_id: …" }`.

### `GET /health`

**`200 OK`** - `{ "status": "ok" }`.

For voice presets, language detection detail, and tiered routing, see
[docs/tts.md](tts.md).

---

## 4. Voice agent conversations

### Endpoints

| Method | Path | Description |
|---|---|---|
| `POST` | `/v1/conversations` | Create a conversation wrapping a live session |
| `GET` | `/v1/conversations/{id}/client-stream` | Client WebSocket (audio in, transcripts + agent audio out) |
| `GET` | `/v1/conversations/{id}/admin-stream` | Admin WebSocket (events out, commands in) |
| `POST` | `/v1/conversations/{id}/stop` | Stop the conversation (Bearer) |
| `POST` | `/v1/auth/refresh` | Mint a fresh access token from a refresh token |
| `GET` | `/health` | Liveness probe (`{"status":"ok"}`) |

Base URL defaults to `http://<host>:8091`.

### `POST /v1/conversations`

Wrap a live session with conversation-level state (wake word, barge-in, end-of-thought).

```json
{
  "wake_phrases": ["hey sap"],
  "wake_phrase_tolerance": 0.4,
  "end_of_thought_mode": "auto_stop",
  "end_of_thought_silence_threshold_seconds": 8.0,
  "barge_in_auto_cancel": true,
  "rolling_correction": { "enabled": true, "mode": "turn_count", "turn_count": 10 }
}
```

| Field | Type | Default | Description |
|---|---|---|---|
| `wake_phrases` | string[] \| null | null | Configured wake phrases; empty/absent skips `listening_for_wake` |
| `wake_phrase_tolerance` | float \| null | 0.3 | Fuzzy-match tolerance in `0.0..=1.0` |
| `end_of_thought_mode` | `"signal_only"` \| `"auto_stop"` \| null | `signal_only` | Outcome when end-of-thought fires |
| `end_of_thought_silence_threshold_seconds` | float \| null | 8.0 | Silence threshold in seconds (must be ≥ 0) |
| `barge_in_auto_cancel` | bool \| null | true | Whether barge-in proactively cancels in-flight TTS |

Every other key is captured verbatim and forwarded to the underlying live-session create
(`POST /v1/live-sessions`). Those keys are not consumed by the voice-agent gateway, so
anything the live gateway accepts (e.g. `rolling_correction`, `progressive_offline_quality`)
may be passed through.

#### Response

**`201 Created`**:

```json
{
  "conversation_id": "9e8d…",
  "session_id": "1f2a…",
  "access_token": "sap_at_v1.…",
  "refresh_token": "sap_rt_v1.…",
  "admin_stream_url": "ws://localhost:8091/v1/conversations/9e8d…/admin-stream"
}
```

| Field | Type | Description |
|---|---|---|
| `conversation_id` | string | Conversation UUID |
| `session_id` | string | Underlying live session UUID |
| `access_token` | string | For the client/admin streams |
| `refresh_token` | string | For `POST /v1/auth/refresh` |
| `admin_stream_url` | string | WebSocket URL for the admin stream |

#### Error table

| Status | Condition | Body |
|---|---|---|
| `400` | `wake_phrase_tolerance` outside `0.0..=1.0` | `{ "error": "wake_phrase_tolerance must be in 0.0..=1.0" }` |
| `400` | Negative `end_of_thought_silence_threshold_seconds` | `{ "error": "end_of_thought_silence_threshold_seconds must be >= 0" }` |
| `500` | Token mint failure | `{ "error": "token_mint_failed" }` |
| `500` | Conversation store failure | `{ "error": "store_failed" }` |
| `502` | Live session create failed (or returned invalid JSON) | `{ "error": "live_session_create_failed" }` |

### `GET /v1/conversations/{id}/client-stream` (WebSocket)

Authenticate with the access token as a query parameter:

```
/v1/conversations/{id}/client-stream?access_token=<access_token>
```

Pre-upgrade rejections: `401` (missing/invalid token, session mismatch, or stopped
conversation), `404` (unknown conversation), `500` (internal error).

Client to server:

- **Binary frames** - raw audio chunks (relayed to the live session).
- **Text frames** - an `auth_refresh` message:

```json
{ "type": "auth_refresh", "access_token": "<new_token>" }
```

Server to client:

- **Binary frames** - agent audio (synthesized by TTS, delivered when conversation-attached
  TTS targets this conversation).
- **JSON text frames** - forwarded live transcript events (`turn_start`, `partial_text`,
  `final_text`, `turn_end`, `correction`) plus `wake_detected` and `stopped`. Transcript
  events are forwarded only while the conversation is active.

### `GET /v1/conversations/{id}/admin-stream` (WebSocket)

Authenticate with the access token as a query parameter:

```
/v1/conversations/{id}/admin-stream?access_token=<access_token>
```

Pre-upgrade rejections match the client stream.

Admin receives everything the client stream receives (as JSON) plus the admin-only
conversation events. Admin to server sends JSON command frames.

#### Events (server to admin)

| Event | Attributes | Delivered to | Description |
|---|---|---|---|
| `wake_detected` | `matched_phrase` | admin + client | Wake phrase matched; conversation transitions to active |
| `barge_in` | (none) | admin only | User started speaking while agent audio was playing |
| `end_of_thought` | (none) | admin only | End-of-thought fired (signal-only mode) |
| `stopped` | (none) | admin + client | Conversation stopped (terminal) |

Forwarded live transcript events (`turn_start`, `partial_text`, `final_text`, `turn_end`,
`correction`) also reach the admin stream while the conversation is active.

#### Commands (admin to server)

| Command | Description |
|---|---|
| `{ "type": "stop_conversation" }` | Equivalent to `POST /v1/conversations/{id}/stop` |
| `{ "type": "cancel_agent_audio", "tts_request_id": "…" }` | Explicitly cancel an in-flight TTS stream |
| `{ "type": "agent_audio_started", "tts_request_id": "…" }` | Register that agent audio playback began for a TTS request |
| `{ "type": "agent_audio_ended" }` | Agent audio playback ended |

### `POST /v1/conversations/{id}/stop`

Stop the conversation. Requires a Bearer access token whose session id matches the path
(`Authorization: Bearer <access_token>`).

**`200 OK`** - `{ "status": "stopped" }` (also returned when the conversation is already
terminal).

**`401 Unauthorized`** - `{ "error": "unauthorized", "reason": "session_id_mismatch" }`.

**`404 Not Found`** - `{ "error": "conversation_not_found" }`.

**`500 Internal Server Error`** - `{ "error": "redis_error" }`.

### `POST /v1/auth/refresh`

Mint a fresh access token from a refresh token.

```json
{ "refresh_token": "sap_rt_v1.…" }
```

**`200 OK`**:

```json
{ "access_token": "sap_at_v1.…" }
```

**`401 Unauthorized`** - `{ "error": "invalid_refresh_token" }`.

Note this response omits `access_token_expires_at`, unlike the live-gateway equivalent.

### `GET /health`

**`200 OK`** - `{ "status": "ok" }`.

For the conversation state machine, wake matching, barge-in/auto-cancel, turn-taking, and
end-of-thought semantics, see [docs/voice-agent.md](voice-agent.md).

---

## Error body convention

Error responses use `{ "error": "<message>" }`. Auth-related rejections may add a
`reason` field, for example `{ "error": "unauthorized", "reason": "session_id_mismatch" }`.
WebSocket pre-upgrade rejections return these same JSON bodies as HTTP responses.
