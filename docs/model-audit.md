# Model audit log and export sinks

Every session, recording, conversation and job start resolves the models that will
process its audio and appends an append-only audit record before any audio is
processed. If the audit write fails, the session or job does not start.

## Record contents

Each record stores:

- model id, immutable version, weight SHA-256 checksum, and manifest precision label
  (recorded in `parameters.precision`);
- purpose/stage (`asr`, `alignment`, `diarization`, `segmentation`, `speaker_embedding`,
  `clustering`, `shadow`, or legacy `embeddings`);
- effective compliance level, zero-retention and foreign-residency settings, whether
  compliance was overridden, and a keyed hash of the override reason;
- effective inference parameters (language, speaker bounds, draft hints, thresholds,
  weights, model window, and similar policy inputs); when invented model output is removed,
  `parameters.invented_text_removed` records `prompt_echo`/`subtitle_credit` counts and
  reason keys (never transcript text);
- optional session and job ids so records can be looked up by session.

Shadow evaluation models configured in `[pipeline].shadow` are included with purpose
`shadow`. Live sessions capture their model snapshot at start, so a manifest reload or
promotion/rollback affects only new sessions; background workers resolve the snapshot
for each job. Shadow evaluations run after primary output and never change transcripts.

All values that may contain patient data (caller/user references, hints, speaker ids,
override reasons, and sensitive keys in parameters) are stored only as HMAC-SHA256
keyed hashes. The key is read from `SAP_AUDIT_HASH_KEY` (64 hex characters), or
generated once and stored per database in `audit_hash_keys`. When a deployment uses
`SAP_AUDIT_HASH_KEY`, verification and lookup commands must export the same key.
Without a configured key and with no stored key row, read paths fail with a
configuration error instead of generating a new key.

The legacy HTTP embedding backend is audited with purpose `embeddings` even when a
validated `[pipeline]` supplies the other stages, because it still processes speaker
matching and snippet audio. Production tamper evidence requires keeping the HMAC key
outside the database (`SAP_AUDIT_HASH_KEY`) and restricting database roles so the
application cannot drop triggers or alter the chain anchor.

## Hash chain and verification

Records have a global sequence number and `prev_hash` / `record_hash` columns. The
hash covers every stored field and the previous record hash. Database triggers reject
updates and ordinary deletes, so records are append-only. Verify the chain with:

```bash
SAP_AUDIT_HASH_KEY=<64-hex-key> DATABASE_URL=postgres://... sap audit verify
```

The command exits non-zero and prints the first broken link sequence, record id,
expected hash and actual hash when a link or record hash is broken. Records can be
looked up by session, model, checksum, override or purpose with:

```bash
sap audit query --session <uuid> --model <id> --checksum <sha256> \
  --override true --override-reason '<text>' --purpose asr
```

The same filters are available at `GET /v1/audit-records` for app credentials with
`jobs:read`, scoped to the caller's app.

## Retention

Audit retention defaults to six years (`189216000` seconds). Configure it with:

```toml
[audit]
retention_seconds = 189216000
```

or `SAP_AUDIT_RETENTION_SECONDS`. Periodic pruning deletes records older than the
retention window while updating a retention anchor so `sap audit verify` keeps
working on the remaining chain. Delivered outbox rows are pruned on the same
schedule.

## Transactional outbox and sinks

Audit records and their outbox rows are inserted in the same transaction. The
outbox dispatcher claims due rows with `FOR UPDATE SKIP LOCKED`, retries failed
deliveries with backoff, and marks successful deliveries complete. Configure sinks
in the server config file:

```toml
[audit]
retention_seconds = 189216000

[[audit.sinks]]
type = "cloudtrail_lake"
name = "cloudtrail"
endpoint = "https://cloudtrail-data.us-east-1.amazonaws.com"
region = "us-east-1"
channel_arn = "arn:aws:cloudtrail:us-east-1:123456789012:channel/abc"
external_id = "sap-audit"
# access_key_id / secret_access_key / session_token fall back to AWS_* variables

[[audit.sinks]]
type = "webhook"
name = "archive"
url = "https://audit.example.test/events"
# bearer_token = "..."
```

The CloudTrail Lake sink requires a non-empty `external_id`, an `https://` endpoint,
a region, and a CloudTrail channel ARN; configuration load rejects invalid sinks before
any outbox rows are enqueued. It calls the `cloudtrail-data` `PutAuditEvents` API with
AWS SigV4 signing and wraps each record in an `auditEvents` entry. The webhook sink
POSTs the record JSON with an optional bearer token.
