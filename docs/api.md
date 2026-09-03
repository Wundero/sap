# API Reference

The gateway exposes a single transcription endpoint plus a status endpoint. The base URL is
`http://<host>:3000`.

## Endpoints

| Method | Path | Description |
|---|---|---|
| `POST` | `/v1/transcriptions` | Submit audio for transcription |
| `GET` | `/v1/transcriptions/{job_id}` | Get job status or final result |
| `GET` | `/health` | Liveness probe (`{"status":"ok"}`) |

---

## `POST /v1/transcriptions`

Submit audio. `multipart/form-data` with two fields:

| Field | Type | Required | Description |
|---|---|---|---|
| `audio` | file | yes | Audio bytes (WAV; see formats below) |
| `request` | JSON string | yes | A JSON-encoded [`TranscriptionRequest`](#transcriptionrequest) |

Example:

```bash
curl -X POST http://localhost:3000/v1/transcriptions \
  -F "audio=@sample.wav" \
  -F 'request={"audio_path":"ignored","num_speakers":2,"webhook_url":"https://example.com/hook"}'
```

> **Note on `audio_path`**: the `request` object's `audio_path` field is required by the
> schema but is **overwritten** by the gateway with the actual stored path — clients should
> send any placeholder string (e.g. `"x"`).

### Responses

**`202 Accepted`** — job accepted and enqueued, result not yet ready (or the gateway is
configured not to hold connections). Body:

```json
{ "job_id": "d0d0e3c4-…", "status": "pending" }
```

**`200 OK`** — job completed within the hold window; body is the full
[`TranscriptResult`](#transcriptresult).

**`400 Bad Request`** — missing `audio`/`request` field, unreadable field, or invalid
`request` JSON. Body: `{ "error": "<message>" }`.

**`500 Internal Server Error`** — filesystem or Redis failure. Body: `{ "error": "<message>" }`.

---

## `GET /v1/transcriptions/{job_id}`

**`200 OK`** — job complete; body is [`TranscriptResult`](#transcriptresult).

**`202 Accepted`** — job in progress. Body:

```json
{ "job_id": "d0d0e3c4-…", "status": "pending" }
```

**`404 Not Found`** — unknown job. Body: `{ "error": "job not found" }`.

**`500`** — Redis error. Body: `{ "error": "redis error: …" }`.

---

## `TranscriptionRequest`

The JSON schema of the `request` field. All fields except `audio_path` are optional.

```json
{
  "audio_path": "x",
  "num_speakers": 2,
  "keyterms": ["AGI", "LLM"],
  "language": "en",
  "webhook_url": "https://example.com/hook",
  "escalation_width": 2,
  "escalation_threshold": 0.05,
  "snr_threshold": 8.0,
  "qa_flag_threshold": 0.70,
  "speaker_source": { "type": "in_cluster", "ids": ["spk-1"], "enrollment_confidence_floor": 0.9 }
}
```

| Field | Type | Default | Description |
|---|---|---|---|
| `audio_path` | string | *required* | Placeholder; overwritten by gateway |
| `num_speakers` | int \| null | null | Hint for diarization / count-only labeling |
| `keyterms` | string[] \| null | null | Domain terms fed to the ASR prompt |
| `language` | string \| null | null | Language hint |
| `webhook_url` | string \| null | null | Deliver result here on completion |
| `escalation_width` | 0 \| 1 \| 2 \| null | 0 | 0=primary, 1=confidence-select, 2=ROVER |
| `escalation_threshold` | float \| null | 0.05 | Agreement score below which a segment escalates |
| `snr_threshold` | float \| null | null | Min SNR (dB) for transcription |
| `qa_flag_threshold` | float \| null | 0.70 | Score below which a segment is flagged for review |
| `speaker_source` | object \| null | null | See below |

### `speaker_source` (tagged union)

Discriminated by `type`:

```json
{ "type": "in_cluster", "ids": ["spk-1"], "enrollment_confidence_floor": 0.9, "enrollment_sample_cap": 20 }
{ "type": "external_api", "user_ids": ["u1"], "api_base_url": "https://snippets.example.com" }
{ "type": "external_postgres", "user_ids": ["u1"], "postgres_url": "postgres://host/db",
  "table_name": "speakers", "user_id_column": "user_id", "audio_snippet_column": "audio_snippet" }
```

When `speaker_source` is absent, the speaker-label worker is a passthrough (unlabeled
`SPEAKER_00` clusters), or count-only if `num_speakers` is set.

---

## `TranscriptResult`

Returned on `200` (held connection, `GET`, or webhook).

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
      ]
    }
  ],
  "dominant_language": "en",
  "duration_seconds": 2.5,
  "completed_at": "2026-09-03T00:00:00Z"
}
```

### `Segment`

| Field | Type | Description |
|---|---|---|
| `start`, `end` | float | Segment bounds in seconds |
| `speaker` | object | `cluster_id` (string), `label` (string\|null), `confidence` (float\|null) |
| `language` | string | Detected language code |
| `text` | string | Transcript text |
| `confidence` | float | ASR confidence (0–1) |
| `snr` | float \| null | Signal-to-noise ratio in dB |
| `escalated` | bool | Whether the segment was re-transcribed |
| `escalation_failed` | bool | Whether escalation was attempted but the model was unavailable |
| `agreement_score` | float \| null | QA agreement score |
| `flagged_for_review` | bool | Whether QA flagged the segment |
| `hypotheses` | object[] \| null | Per-model hypotheses (`model`, `text`, `confidence`) |
| `contested_spans` | object[] \| null | 3-way ROVER QA contested spans (`start_word`, `end_word`, `text`, `margin`) |

`label` is populated only when `speaker_source` was set; `cluster_id` is always present.

---

## Webhook payload

`finalize` POSTs the [`TranscriptResult`](#transcriptresult) JSON to `webhook_url` with
`Content-Type: application/json`. Delivery is best-effort: failures are logged and the job
is still considered complete (the result remains retrievable via `GET`).

---

## Errors

| Status | Meaning |
|---|---|
| `400` | Malformed request (missing field, invalid JSON) |
| `404` | Unknown job |
| `500` | Internal (Redis/filesystem) failure |

Error bodies are `{ "error": "<message>" }`.

## Not implemented (MVP)

- **Authentication** — the gateway expects internal/VPC-only access; no auth or API keys.
- **Rate limiting** — not implemented; deploy behind a reverse proxy if exposed.
- **Audio formats** — WAV (16 kHz, 16-bit PCM mono) is required and validated during
  preprocess; MP3/FLAC are not supported by the current decode path.

## Live transcription API

Streaming (WebSocket) transcription is documented separately — see
[docs/live-api.md](live-api.md) for the event schemas and session endpoints.
