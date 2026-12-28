# Speaker snippets

Speaker snippets are caller-owned identities with retained audio samples and computed
embeddings. The platform does not model consent, tenancy, or who may use an identity; the
calling system is authoritative for those rules.

## API

Create a speaker with the caller's stable identifier:

```http
POST /v1/speakers
Content-Type: application/json

{"external_id": "customer-123", "display_name": "Alex"}
```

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
audio (migration `0029_speaker_embedding_model.sql`). See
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
clusters, it groups each cluster's utterance intervals from the WAV audio (bounded to the
first 30 seconds of that speaker's speech), extracts a cluster embedding, and compares it
to the centroid of each speaker's sample embeddings.
A match at or above cosine similarity `0.7` fills the speaker's `external_id` and display
name. A job policy may override this with `speaker_match_threshold` (0.0–1.0) and restrict
matching with `speaker_ids`.

## Current limits

- Matching currently supports WAV audio only and runs in the asynchronous worker;
  provisional live transcripts do not match snippets yet.
- Embeddings are stored as a float array in Postgres; moving to pgvector and approximate
  similarity search is future work.
