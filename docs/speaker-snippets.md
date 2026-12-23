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
`{"embedding": [ ... ]}`. Without a configured embedding service this endpoint returns
`503`.

Delete one sample or the entire speaker:

```http
DELETE /v1/speakers/{speaker_id}/samples/{sample_id}
DELETE /v1/speakers/{speaker_id}
```

Audio bytes are deleted from their destination after the corresponding database record
is removed. A failed blob deletion can leave an unreferenced object for lifecycle cleanup.

## Current limits

- Transcription does not yet match diarization clusters against stored speaker samples.
- Embeddings are stored as a float array in Postgres; moving to pgvector and adding
  similarity matching is future work.
- The embedding service endpoint itself is a new contract and is not yet implemented by a
  model service in this repository.
