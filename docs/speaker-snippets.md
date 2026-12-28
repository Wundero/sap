# Speaker snippets

Speaker snippets are caller-owned identities with retained audio samples and computed
embeddings. The platform does not model consent, tenancy, or who may use an identity; the
calling system is authoritative for those rules.

## API

Create a speaker with the caller's stable identifier:

```http
POST /v1/speakers
Content-Type: application/json

{"external_id": "customer-123", "display_name": "Alex", "candidate_names": ["Dr. Alex", "Alex"]}
```

`candidate_names` is an optional ordered list of names a speaker may be called in
conversation. They are returned on `GET /v1/speakers/{speaker_id}` and used for
in-transcript name replacement during matching.

Inspect the speaker and its samples:

```http
GET /v1/speakers/{speaker_id}
```

Add a sample by sending raw audio. The destination defaults to the configured default
and may be selected with `?destination=`:

```http
POST /v1/speakers/{speaker_id}/samples
Content-Type: audio/wav

<audio bytes>
```

Samples are limited to 10 MiB. The server stores the audio in the audio destination, calls
the configured embedding service (`SAP_EMBEDDING_URL` or `embedding.url`), and records the
embedding and audio metadata in Postgres. The embedding service contract is
`POST /embed` with raw audio bytes and an `audio/*` content type, returning
`{"embedding": [ ... ]}`. The diarization service exposes this endpoint using its
configured backend (3D-Speaker or speakrs WeSpeaker). Without a configured embedding
service sample creation returns `503`. Each sample records the embedding model id; when
the configured model id changes, the server re-embeds stale samples from their retained
audio (migration `0031_speaker_embedding_model.sql`). See
[diarization-backends.md](diarization-backends.md).

Delete one sample or the entire speaker:

```http
DELETE /v1/speakers/{speaker_id}/samples/{sample_id}
DELETE /v1/speakers/{speaker_id}
```

Audio bytes are deleted from their destination after the corresponding database record
is removed. A failed blob deletion can leave an unreferenced object for lifecycle cleanup.

## Matching during transcription

When a worker has an embedding service configured and diarization produced speaker
clusters, it groups each cluster's utterance intervals from audio decoded once to 16 kHz
mono PCM (bounded to the first 30 seconds of that speaker's speech), extracts a cluster
embedding, and compares it to the centroid of each speaker's sample embeddings.
A match at or above cosine similarity `0.7` fills the speaker's `external_id` and `name`.
A job policy may override this with `speaker_match_threshold` (0.0–1.0) and restrict
matching with `speaker_ids`. Speaker matching uses the same `SpeakerSource` abstraction
for stored speakers, external APIs and external Postgres tables. A policy `speaker_labels`
map keyed by the speaker's `external_id` overrides the resolved display name (for example
to `Clinician`).

When `replace_labels_in_transcript` is true (the default), spoken candidate names of
matched speakers are rewritten to their resolved label using the same literal
case-insensitive text engine as find/replace, with utterance words and timestamps kept
consistent. A candidate name shared by matched speakers with different resolved labels is
left unchanged. Set `replace_labels_in_transcript: false` to keep spoken names untouched.
`channel_speakers` may supply per-channel speaker settings (`min_speakers`, `max_speakers`,
`speaker_ids`, `speaker_match_threshold`, `speaker_labels`, `replace_labels_in_transcript`);
absent fields fall back to the request's top-level policy. Channel overrides apply to
asynchronous worker jobs (including closed sessions); provisional live windows use only
the top-level session policy.

Candidate names, speaker ids, speaker labels, and channel settings are bounded: up to 128
candidate names of 128 characters each (2048 characters total, no empty or case-folded
duplicate names), 64 channel entries, 128 label entries per map, 100 speaker ids per list,
512 bytes per speaker id or label key, and 128 characters per label value.

## External speaker sources

External sources are configured by the sysadmin in the server TOML file and allowed per
app with `POST /v1/admin/apps/{app_id}/speaker-sources` (`{"name": "directory"}`).
Credentials, URLs, connection strings and table/column names stay in server
configuration; they never appear in job policies, logs or API responses.

```toml
[speaker_sources]
default_cache_ttl_seconds = 7200 # fallback when Cache-Control is absent (2 hours)

[speaker_sources.sources.directory]
type = "api"
base_url = "https://snippets.example.com"
allowed_hosts = ["snippets.example.com"] # defaults to the base_url host
# token = "..." # optional bearer token
# cache_ttl_seconds = 3600
# [speaker_sources.sources.directory.compliance]
# level = "private"
# zero_retention = true
# foreign_residency = false

[speaker_sources.sources.hr]
type = "postgres"
url = "postgres://readonly:password@db.example.com/hr"
table_name = "speaker_snippets"
user_id_column = "user_id"
audio_snippet_column = "audio"
```

A request selects a configured source by name and supplies only user ids, bounded to
100 ids of at most 512 bytes each:

```json
{
  "policy": {
    "speaker_source": {"name": "directory", "user_ids": ["u1", "u2"]},
    "speaker_match_threshold": 0.7
  }
}
```

Unknown sources and sources not allowed for the app are rejected when the request is
created. Old per-request fields such as `api_base_url`, `postgres_url`, `table_name`,
`user_id_column` and `audio_snippet_column` are rejected as unknown fields. `speaker_ids`
(stored speakers) and `speaker_source` cannot be combined.

- **External API:** fetches `GET {base_url}/api/user-audio-snippets/{urlencoded_user_id}`
  per id. Only approved hosts are used, redirects are not followed, connect and request
  timeouts apply, responses are capped at 10 MiB, and JSON/HTML content types are rejected
  as non-audio. `Cache-Control` `no-store`, `no-cache`, `max-age` and `must-revalidate` are respected
  with the configured default TTL (2 hours). Cached snippets live only in process memory,
  are isolated per app and source, expire, and are bypassed for zero-retention sessions.
- **External Postgres:** validates all identifiers against `^[A-Za-z_][A-Za-z0-9_]*$`
  before quoting them, binds user ids as `$1` array parameters, and uses an ephemeral
  connection in a read-only transaction with a statement timeout.
- **Missing or undecodable snippets:** a missing row, 404/410 response, non-audio content
  type, oversized response or undecodable audio skips that id instead of failing the job.
  The job transcript result includes `skipped_speaker_ids` listing those ids.
- **Compliance:** external snippets are voice data. Each source has an optional
  `[compliance]` declaration (defaults to remote `open`, retained, foreign-residency) and
  must satisfy the session's compliance requirements for audio and embeddings. External
  sources also require a configured embedding service.

## Current limits

- There is no speaker update endpoint; candidate names are set when a speaker is created.
- Matching runs in the asynchronous worker; provisional live transcripts do not match
  snippets yet.
- Embeddings are stored as a float array in Postgres; moving to pgvector and approximate
  similarity search is future work.
