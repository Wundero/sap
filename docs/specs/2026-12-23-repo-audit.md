# Repository audit for the unified platform

This describes the repository as found, not the target design.

## Physical shape

The Rust workspace contains roughly sixty packages: shared crates plus separate binaries
for each pipeline stage, each model gateway, the HTTP gateway, live transcription, TTS,
and the voice agent. Three model-serving services use separate runtimes and are outside
the Rust workspace.

The split follows pipeline steps and protocols. A change to transcription policy,
transcript representation, or storage commonly crosses several services. Shared crates
mostly contain transport and queue types, not the processing decisions those services
make.

## State and queues

Redis Streams carry pipeline stages, consumer groups, pending work, retries, dead letters,
and much job state. Redis also holds live and TTS/agent state. The Rust services with a
direct Redis dependency include nearly every pipeline worker and gateway.

Postgres is used for speaker enrollments and samples and by the admin application. The
admin dashboard reads job, stage, and configuration tables that the pipeline does not
populate; this mismatch was already recorded in `docs/discoveries/archive.md`. There is no
transactional relationship between Redis job progress and speaker or session rows in
Postgres.

This blocks the decision that Postgres is authoritative. Queue recovery relies on Redis
consumer recovery, while durable product state lives elsewhere. Moving only the queue
would leave job state split across two systems; the job, attempt, and result model need
to move together.

## Audio and storage

Workers exchange audio and intermediate files through a shared-volume path. Uploads,
worker inputs, model inputs, recordings, and generated outputs assume that path or local
files inside a service. Speaker sample records retain paths to that volume. There is no
storage boundary that a remote worker or a non-filesystem destination can satisfy.

Model clients mostly accept in-memory audio bytes. That is independent of the shared
volume, but whole-file byte arrays and base64 requests require the sender to load and
copy entire audio files. They do not provide a natural boundary for a time range shared
by live and asynchronous processing, nor a bounded-memory path for long recordings.

The path-based parts must be replaced. The byte-based model calls are reusable as a
starting point but need range-oriented or streamed contracts for large audio and shared
processing.

## Processing and transcript models

Asynchronous workers implement preprocessing, diarization, transcription, alignment,
reconciliation, QA, labeling, and finalization as separate stages with stage-specific
records. Live services implement turn detection, fast transcription, correction, session
handoff, and multi-stream handling separately. Some model clients and low-level types are
shared; the policy and result assembly are not.

Consequences include two representations of transcript progress, different revision
rules, and a live result that only approaches asynchronous quality through a separate
correction service. Adding a processing policy requires deciding where it belongs in both
paths. This directly conflicts with the goal that live and async share processing.

The live path also has no concept of a client-produced draft. Client capture is reliable
delivery only: it records and uploads audio, but does not produce transcript input.

## Streaming output and agents

TTS has its own gateway and model routing. The voice agent has another gateway and owns a
conversation state machine around live transcription and TTS. Some session state is in
Redis. Both are useful sources of behaviour and edge-case tests, but neither is arranged
as a capability of the main API process. Their model and stream contracts are not shared
with transcription beyond common transport code.

They need durable sessions and turns in Postgres, an API surface in the common service,
and direct real-time model calls. They do not need to become asynchronous jobs.

## Client SDK

`packages/sap-client-sdk` implements reliable browser capture: local persistent buffering,
sequenced chunks, retry, a fallback upload path, and service-worker support. It does not
control live sessions or expose results, submit asynchronous jobs, manage snippets, or
transcribe locally. Those are intentionally outside the current work and should be
documented rather than built.

Local transcription is also outside the current server design. The session protocol
needs to accept draft annotations so a future client can use Moonshine or another local
model without making that model part of the server protocol.

## What is worth keeping

- Audio decoding, format handling, and model-result types where they are independent of
  queue and storage paths.
- Model-service clients and their wire contracts, after removing whole-file assumptions
  where large inputs require it.
- Reconciliation, confidence, timestamp, and speaker-matching algorithms, with their
  unit tests.
- Live transport framing, chunk sequencing, reconnect, turn, and multi-channel tests as
  behavioural references.
- Reliable capture SDK and its browser tests.
- Model-serving processes, which remain independently deployed.

The pipeline worker services, gateways, Redis crates, queue abstractions, stage schemas,
shared-volume helpers, and endpoint-specific tests are implementation of the old shape.
They are not a foundation to preserve. Their useful behaviour should be covered by tests
in the new processing, session, and API code before they are deleted.

## Structural replacements

| Current assumption | Replacement |
|---|---|
| One deployment per stage or gateway | Two roles in one application: API and worker |
| Redis owns progress and recovery | Postgres jobs, work items, attempts, leases, fencing, and results |
| Shared filesystem joins services | Audio-store contract with configured destinations |
| Stage-specific transcript records | One transcript, utterance, segment, and provenance model |
| Live correction separate from async | One processing library with caller-selected policy |
| Client capture has no protocol role | Opt-in untrusted draft annotations attached to session audio |
| TTS and agent are separate gateways | Capabilities in the API role with durable session/turn records |
| Admin reads separate tables | API and admin read the same authoritative records |

The admin application is not a dependency of this restructuring. Its replacement can be
designed after the API and state model exist; keeping its current queries would preserve
the split that the restructuring removes.

## Main risks found

- Long-running model calls and long audio make leases, cancellation, and idempotent
  result writes central. They cannot be added as an afterthought to the work queue.
- Moving audio out of shared storage changes every boundary that reads a file path,
  including speaker samples and model requests that currently assume complete inputs.
- The current tests exercise many useful failure cases but through old service and Redis
  fixtures. Deleting services and fixtures together would lose those cases; porting them
  first is part of the work.
- Client drafts enter through an untrusted boundary. Their storage and display are
  straightforward; allowing them to guide agents or tools would require a separate
  safety decision.
