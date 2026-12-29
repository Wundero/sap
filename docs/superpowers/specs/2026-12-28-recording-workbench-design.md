# SAP Recording Workbench — design

## Intent

A local, single-user Next.js app at `apps/demo` for exercising SAP recording behaviour and
comparing runs. A developer configures a run, starts it, and can start another without
waiting for earlier processing. It covers live and async transcription, client-side drafts,
speaker enrolment and matching, observed timings, and coarse configurable cost estimates.

## Decisions

- Browser-direct, server bookkeeping. The browser uses the workspace client SDK directly
  against SAP for capture, streaming, local drafts, chunked uploads, file uploads, speaker
  samples, and live observations. The Next server uses the workspace server SDK to create
  async jobs after uploads, read authoritative recording/job/transcript state, reconcile
  runs, and check health. It does not proxy audio and has no queue worker.
- SAP has no CORS middleware, so a same-machine browser page on another port cannot call it
  directly. The local Compose stack includes a stateless Caddy relay on `:8090` that adds
  CORS headers and forwards HTTP/WebSocket traffic to SAP. `SAP_BASE_URL` is server-facing;
  `SAP_BROWSER_URL` is browser-facing and defaults to the same value for CORS-enabled
  remote deployments. The relay stores nothing and preserves the browser-direct SDK path;
  SAP itself is unchanged.
- SAP owns audio, processing, and queue concurrency. The demo owns only its run history,
  metrics, speaker directory, settings, and transcript snapshots.
- No login. The app is a trusted local tool. SAP URL/key come from server environment and
  are given to the browser through a same-origin config endpoint because the client SDK
  talks to SAP directly. A remote SAP must use HTTPS. This is not safe for public hosting.
- The browser has three input modes: Live; Record then process (durable recordings upload +
  finalize); Direct file upload (async jobs). One microphone capture at a time, but a new
  capture can start after the previous one stops and submits. Uploads and SAP jobs are
  independent and never serialized by the app.
- Live draft source is Server or an on-device SDK model. Models download and load before
  capture starts, with progress and cancel. Automatic SDK fallback to server live
  transcription is reported. Async modes have final transcripts only. There is no final
  model selector.
- Final options: optional language, speaker-count bounds, and selected known speakers with
  optional match threshold. Timings are always shown. Diarization is not a request switch:
  it only runs in the final pass when the SAP deployment has it configured. The app does
  not claim to detect deployment capabilities; SAP results, errors, and model provenance
  are authoritative. Snapshots hold requested settings, not guessed effective defaults.
- Speakers: create named SAP speakers, record short 16 kHz mono WAV snippets or upload WAV,
  add them through the client SDK, and select speakers on runs. This tests known-speaker
  matching, not independent 1:1 verification.
- Analytics store observed facts only. Costs are itemised using current editable rates and
  observed captured-audio minutes handled by: the final pipeline, server live
  transcription, and on-device drafting. A blank rate is unpriced; zero is free. No cost
  amount is stored. The UI calls these estimates based on observed proxies, not SAP
  compute or a bill.
- shadcn/ui is the base. Agents UI components are adapted for recording visualisation and
  transcript presentation, without adding LiveKit as a runtime or transport.
- The app bundles Cactus Whistle for on-device drafts. The SDK's other optional runtimes
  are hidden in this app because their published browser builds pull Node-only branches
  (`module`, `worker_threads`) into the Next client build. This keeps the local-model path
  usable without changing the SDK.

## Data

- `runs`: feature snapshot, requested settings, status, SAP recording/job/audio ids,
  timestamps, latest transcript snapshot, observed metrics, error.
- `run_events`: observed timestamps and state/timeline entries.
- `speakers`: remembered SAP speaker id, external id, display name, sample count.
- `settings`: cost rates.

Audio is never stored in the demo database. SAP is re-read when available; snapshots keep
the UI usable when it is not.

## Lifecycle

Starting creates a run and its feature snapshot. Capture/upload/submission happens in the
browser. Active captures and uploads heartbeat the run so a long session is not mistaken
for abandoned work. Once SAP accepts the work, the run is independent of that tab, and a
lost bookkeeping response never marks accepted work failed; the server reconciles runs that
still carry a SAP recording id even if their local status is still recording/uploading.
Closing the page stops only in-progress capture/upload; leaving a live page finalizes an
active live capture instead of abandoning it, and leaving a clip capture cancels it.
Reopening reconciles unfinished runs from stored SAP ids. Reconciliation runs on run API
requests and while a page polls active runs, before the stale sweep. Completion times are
coarse observed polling times. Interrupted pre-submission work is failed or cancelled. No
app-level retry or resume queue is promised.

## Packaging

- `apps/demo` in the Bun workspace: Next App Router, strict TypeScript, Drizzle ORM with
  generated SQL migrations, `postgres`, zod, Tailwind/shadcn.
- `apps/demo/docker-compose.yml` starts the demo Postgres on a non-conflicting port with its
  own volume plus the CORS relay described above. The app runs on the host with Bun.
- SAP runs from the existing `docker/platform-compose.yml` or a remote URL. The README
  documents API, worker, model services, and the model manifest/cache needed for on-device
  drafts. Chromium is the primary browser.
- Unit tests cover feature validation, policy conversion, metric/event merging, cost
  arithmetic, and reconciliation/state mapping with a fake SAP gateway. Typecheck, build,
  and migrations must pass. Real microphone, model-download, and SAP flows are verified
  manually against the documented local stack.

## Non-goals

Batch sweeps or predefining combinations; exact SAP compute metering; SAP server/SDK
feature changes; multi-user access; transcript editing; mobile-first UI; LiveKit as a
transport or session provider.
