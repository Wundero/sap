# Unified speech platform design

## Intent

Replace the current collection of independently deployed speech services with one
self-hosted platform. Postgres is the only authoritative store, audio bytes live in
configured object storage, and live and asynchronous transcription run the same
processing code.

The product is v0. Existing HTTP and WebSocket contracts, database tables, and service
boundaries carry no compatibility obligation.

## Goals

- One API for asynchronous transcription, live transcription, speaker snippets,
  streaming TTS, and conversational voice agents.
- Live transcription whose final result is produced by the same processing path as
  asynchronous transcription.
- A client may supply on-device transcript drafts instead of receiving server-generated
  live transcripts. Drafts are untrusted and never become final output.
- One deployment artefact with selectable API and worker roles. The roles can run on one
  host or scale independently across hosts.
- All durable state in Postgres. No Redis, embedded database, or second SQL dialect.
- Audio stored through named destinations configured by a sysadmin, initially local
  filesystem (including EBS/EFS mounts) and S3-compatible storage.
- Speaker snippets can be created through an API. The caller owns consent, tenancy, and
  authorization of speaker identities.
- Concurrent asynchronous processing driven by workers, not by a multi-file batch API.

## Non-goals

- An SDK for transcription control, results, snippets, or on-device transcription in
  this work. The SDK's current capture guarantees remain separate, and future client
  capabilities are recorded in `docs/sdk-gaps.md`.
- Server-side management of speaker consent, tenant isolation, or snippet ownership.
- Multiple database engines beneath a generic SQL interface.
- A single-node embedded deployment mode.
- Distributed cross-node KV-cache sharing or model-state migration between nodes in
  this work; session affinity is the default and distributed KV cache stays out of scope
  unless profiling shows a need.
- Preserving the existing pipeline stages, schemas, admin dashboard, or service
  boundaries.

## Runtime shape

One Rust binary has two roles:

- `api`: public HTTP and WebSocket connections, live sessions, TTS streams, agent turns,
  and enqueueing durable work.
- `worker`: claims and executes durable work.

Configuration may enable either or both roles. A local process normally enables both.
Production scales them independently. Model execution has two supported tiers under the same model
registry and stage contracts (#34): in-process Rust inference (`native`, primarily
Candle, or `onnx`) and separate HTTP model-serving processes (`sidecar`). Either tier
is selected per immutable model version in its manifest and pipeline configuration.
In-process models are owned by the process that runs them and are shared within that
process; sidecars remain available for GPU-heavy or separately scaled runtimes, and a
pipeline may mix both tiers (for example in-process ASR with a sidecar diarizer).

In-process inference must not be able to take down live API connections. Model loading
failures are non-fatal in API-only processes (combined API+worker and worker-only
processes fail fast at startup), inference runs off the async reactor under bounded
concurrency, and model errors or task panics become per-request failures (sessions
remain connected, workers retry the job) while a failed manifest reload keeps the last
valid snapshot. Hard process faults (for example a GPU driver crash or an abort build's
panic) still require separating the model into a worker process or sidecar.

A WebSocket is attached to one API process for its lifetime. Durable session state is in
Postgres, so a reconnect may attach to another process. Connection-local buffering and
decoder state are discarded on disconnect and rebuilt from acknowledged input.

There is no scheduler process. Work rows become claimable at their `available_at` time.
Completing a work item and inserting any successors happens in one transaction.

## Clustering and model placement

Clustering is optional. A single-node deployment needs no cluster configuration and
starts no iroh endpoint or gossip topic. When enabled, every node runs the same binary,
has an iroh endpoint keypair, and joins a shared iroh-gossip topic.

Gossip carries only ephemeral control state: node advertisements (hardware, loaded model
versions, current load, and desired model requirements), deterministic model placement
plans, and session affinity/routing metadata. It never carries jobs, sessions,
transcripts, audio, credentials, or other durable records. Postgres remains the only
authoritative datastore and object storage remains the audio store. Model weights
continue to be fetched directly from S3 by each node into its verified local cache; they
never travel through iroh or gossip.

Nodes bootstrap from configured seed peer ids or from platform discovery that resolves
platform names to initial iroh endpoint ids (for example DNS TXT records). Every gossip
envelope is signed with the sender's iroh endpoint key and is admitted only when the
sender is explicitly allowlisted or presents the shared cluster join secret. Messages
from unknown, forged, or unadmitted peers are rejected and never enter cluster state.

Each node detects its hardware at startup and advertises hardware, currently loaded
models, load, and the model requirements derived from the validated model registry and
pipeline. Placement is computed locally by every node from the same gossiped state with
a deterministic, hardware-aware, load-balanced algorithm: there is no central scheduler
and no placement service to fail. When nodes join, leave, expire, or load changes, each
node recomputes the same plan and converges by loading or unloading the models assigned
to it. Nodes that cannot meet a model's hardware requirement are not candidates; a model
with no eligible node stays unplaced rather than being assigned to an incapable node.

A live session is pinned to one node while that node is healthy. Routing uses a
deterministic ordered placement (active node first, healthy fallbacks after) and keeps
the current active node stable while it remains healthy. If the node drains, fails, or
its heartbeat expires, the session fails over to the next healthy candidate. Session
state is not migrated over the mesh: connection-local buffering and decoder state are
discarded and rebuilt from Postgres and acknowledged input, as on any reconnect. Durable
session records, jobs, work items, leases, fencing tokens, transcripts, and audio remain
in Postgres and object storage, so mesh or gossip loss never loses durable work. Workers
continue claiming durable work from Postgres independently of cluster state, and a
single node keeps operating standalone if the mesh is unavailable. Distributed
cross-node KV-cache sharing or cache migration is out of scope unless profiling shows
session affinity is insufficient.

## Domain model

The domain is defined once and used by storage, processing, and the API.

- **Audio destination**: named storage configuration managed by a sysadmin. One is the
  default. A job or session may name an allowed destination.
- **Audio object**: immutable bytes with a destination, key, media type, duration, and
  checksum. Uploads may be completed progressively, but published audio is immutable.
- **Speaker**: a caller-owned external identifier plus an optional display name.
- **Speaker sample**: a short audio object and its embedding, belonging to a speaker.
- **Job**: a request to process published audio under a policy. Policy includes model
  quality, language, diarization bounds, speaker matching, and optional destination.
- **Work item**: one claimable operation for a job, including its input span and stage.
  Attempts, leases, and a fencing token belong here.
- **Transcript**: the canonical result for an audio scope. It contains utterances,
  segments, words, time ranges, language, and model provenance.
- **Utterance**: a contiguous spoken unit with a time range, optional speaker, and text.
  Live and async produce the same structure.
- **Session**: a durable live interaction, optionally with several audio streams and
  channels. It owns turns, draft inputs, and a link to final processing.
- **Agent turn**: a request/response exchange belonging to a session, with references to
  input utterances, model output, and synthesized audio.

Final and provisional results are the same transcript structure with explicit status
and provenance. Revision replaces a final result or marks a provisional result stale; it
does not introduce a second transcript format.

## Processing

A processing library operates on an audio object plus a time range and produces domain
results. It owns audio decoding, voice activity, diarization, model invocation,
reconciliation, speaker matching, and formatting. Callers select a policy; they do not
implement separate processing paths.

Live processing runs directly in the API role for latency. Asynchronous processing runs
in workers. Both invoke the same operations and model clients. Accurate whole-file
processing can use context unavailable to a live turn and publish a final transcript
that replaces the provisional live version.

TTS and agents share model clients, audio storage, sessions, and transcripts. They are
not forced through transcription jobs: their streaming path is immediate, while their
durable session and turn records are written to Postgres. Generated audio is stored only
when a feature needs it after the stream ends.

Workers may process different jobs concurrently. Concurrency limits belong to worker
capability and model capacity, not to a batch API.

## Client-provided drafts

A session opts into client drafts and states whether drafts replace server live
transcription. The client sends draft ranges with text and optional timing information
over the session protocol. A range must refer to uploaded audio and is validated against
that audio's duration and channel before storage.

A draft is an annotation, not a transcript:

- It is labelled with its client source and remains untrusted.
- It may be shown to the user and retained as context for the final pass.
- It cannot set a final transcript, speaker identity, language, or job state.
- It cannot be passed to an agent or tool-calling path as instructions. Such paths read
  final server-produced transcripts, or wait for them.
- Final processing decodes the audio itself. A draft can be a bounded decoding hint,
  but final text and timings come from the server's models.

If a client sends drafts but does not upload the referenced audio, they remain unusable
and the session cannot produce a final transcript. The final pass is scheduled only when
committed audio exists.

This makes client drafting a policy on a session, not another transcription pipeline.

## Persistence and work

Postgres stores all durable records. Audio bytes, embeddings' source files, and large
model artefacts are not stored in it; transcripts and bounded metadata are.

Work claiming uses a transaction that selects an available item, locks it without
blocking other claims, assigns a time-limited lease, and increments its fencing token.
A worker renews its lease while active. Every write made on behalf of a lease includes
the token, so a worker that lost its lease cannot overwrite newer work. Expired items
become claimable again. Attempts record failures and retry times; exhausted items become
terminal failures.

Operations that call external models are at-least-once and must be idempotent at their
result boundary. Workers write a result and complete their work item transactionally
where the result is local; model outputs are stored with operation identity so a retry
does not create duplicate segments.

Postgres notifications may wake idle workers, but correctness uses polling. Notifications
are not durable state.

Completed work and job history follow a retention policy so queue and result tables do
not grow without bound. Active work is never removed by history retention.

## Audio storage

An audio-store interface offers streaming reads and writes, deletion, existence and
metadata lookup, and temporary local files for tools that require paths. It does not
expose provider-specific signed URLs as core operations. The first implementations are
local filesystem and S3-compatible object storage.

Postgres records the destination name and key. Workers resolve the destination from
configuration; keys are never interpreted as arbitrary filesystem paths. Inputs and
outputs may use different destinations under one job policy.

Retention is explicit. Platform deletion removes recorded objects; bucket lifecycle rules
may remove them earlier, so readers must handle missing objects as a normal failure.
Uploads are not published as audio objects until their required bytes are complete.

## Speaker snippets

The minimal API creates a speaker using a caller-supplied external identity, adds samples
from uploaded or existing audio ranges, lists samples, and deletes a speaker or sample.
Sample creation computes and stores an embedding and retains the audio through the audio
store. Transcription requests may reference speakers by external identity.

Speaker matching uses a `SpeakerSource` abstraction with three implementations: stored
speakers (enrolled in sap), an external HTTP API that returns one raw audio snippet per
user id, and an external Postgres table holding `(user id, bytea audio snippet)` rows.
External snippets are decoded and embedded at match time and never written back to sap.
Missing or undecodable snippets are skipped and the skipped ids are recorded on the
result rather than failing the whole job.

**Named-source decision.** As with audio destinations, a sysadmin configures named
external sources and allows them per app; a job policy names a source and supplies only
caller-owned user ids. The pre-redesign design accepted a base URL or database connection
string in every request. That is intentionally not restored: requests now come from
several apps and job policies are stored in Postgres, so per-request URLs would persist
credentials and let callers direct workers at internal addresses. Configuration holds the
URL/connection string, table and column names, approved hosts, optional bearer token and
compliance profile; policies hold only a source name and user ids, and credentials never
appear in policies, logs or API responses. The trade-off is that callers cannot add a new
source on the fly; a sysadmin must configure and allow it first.

External API fetches only approved hosts, reject redirects, and enforce connect/request
timeouts and a bounded snippet size. Responses respect `Cache-Control` (`no-store`,
`max-age`, `must-revalidate`) with a two-hour default TTL; the transient snippet cache is
isolated per app and source, expires, and is bypassed for zero-retention sessions. External
Postgres identifiers are validated against a strict allowlist before being quoted, user
ids are bound as parameters, and each ephemeral connection runs in a read-only transaction
with timeouts. Both external source types carry compliance metadata and are checked
against the session requirements like model backends; the platform still does not decide
who may use an identity or whether consent exists. Rich enrollment workflows and
client-side management are deferred.

## Source layout

The workspace is organised by responsibility, not deployable feature:

- domain types and policy definitions;
- Postgres repositories, migrations, and work claiming;
- the audio-store contract and its filesystem/S3 implementations;
- model-service clients;
- the shared processing library;
- session/realtime protocol and engines for transcription, TTS, and agents;
- the HTTP/WebSocket API;
- worker handlers;
- the binary that selects roles.

A crate may contain several related modules; a crate is not a deployment unit. The
existing per-stage worker services, gateways, Redis crates, queue abstractions, and
shared-volume helpers are removed as their behaviour is absorbed. In-process model backends live in workspace crates behind the shared stage contracts;
separately built model-serving processes stay outside the workspace where they own
separate runtimes.

Reusable pieces should be extracted rather than copied: audio decoding, model clients,
reconciliation algorithms, and tested protocol logic. Existing application services are
primarily a source of behaviour and tests, not code to move wholesale.

## Delivery order

1. Define the domain, Postgres schema, work claiming, and audio store; prove crash and
   lease recovery without models.
2. Build one asynchronous transcription path through the shared processing library and
   worker role. This establishes the canonical transcript and final-result semantics.
3. Put the API role over that path and add audio upload, jobs, and results.
4. Add live sessions that produce provisional results through the same processing
   library and enqueue a final pass on closed audio.
5. Add client-draft input to sessions, then speaker snippet APIs and matching.
6. Move TTS and agents onto the API role and shared session/audio/model contracts.
7. Remove the old services, Redis dependencies, shared-volume code, and obsolete tests
   only when each replacement has coverage.

## Open design details

These are implementation-level decisions for the plans that follow: exact table and
index shapes, claim-query locking, retention defaults, destination selection policy,
model capability declarations, and how much live decoder state a reconnect can rebuild.
They must not reopen the choices above without a concrete constraint.

The untrusted-draft boundary is deliberate: drafts may help final transcription but do
not feed agent decisions. Allowing that later requires a separate decision about prompt
injection and tool authorization, not merely a new session option.
