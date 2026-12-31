# SAP Recording Workbench

A local, single-user Next.js workbench for exercising SAP's live, recorded, and uploaded
recording paths. It runs real workspace SDK calls against SAP, stores its own run history
and settings in a separate Postgres database, and never proxies audio through Next.

Use it to compare:

- live transcription with server or on-device drafts;
- final transcripts with diarization, known-speaker labels, and utterance/word timings;
- record-then-process through the reliable recordings upload path;
- direct file upload through async jobs;
- enrolled speaker snippets and known-speaker matching;
- voice push-to-talk, conversation and always-on sessions with local or SAP
  transcription, wake phrase/quiet settings, and live session counters;
- observed timings, local draft behaviour, and coarse configurable cost estimates.

Runs are independent. Once a recording or upload is submitted, you can start another run
without waiting for earlier final processing. SAP decides queue concurrency.

## Requirements

- Bun 1.5+
- Docker + Docker Compose
- Chromium for microphone capture, OPFS durability, and on-device drafts
- An SAP deployment with an API, a worker for final processing, and any model services you
  want to exercise (ASR and, for diarization/speaker matching, diarization/embedding)

Tested SDK versions are the workspace packages `@sam-audio/client-sdk` and
`@sam-audio/server-sdk`; no published SAP packages are used.

## Run locally

From the repository root:

```bash
bun install
cp apps/demo/.env.example apps/demo/.env.local
docker compose -f apps/demo/docker-compose.yml up -d
bun run --cwd apps/demo db:migrate
bun run --cwd apps/demo dev
```

Open <http://localhost:3000>. The app database is on port `55432` so it cannot collide with
SAP's Postgres on `5432`.

`.env.local`:

```dotenv
DATABASE_URL=postgres://demo:demo@localhost:55432/demo
SAP_BASE_URL=http://localhost:8080
SAP_API_KEY=sapk_...
```

- `SAP_BASE_URL` is used by both the Next server SDK and the browser client SDK. SAP must
  allow requests from the demo origin; the API CORS layer in `feat/api-cors` provides this
  for local and cross-origin browser use.
- `SAP_API_KEY` is an SAP app key with the scopes needed for the tested features
  (`audio:write`, `jobs:read`, `live:use`, `snippets:write`). Leave it empty only when SAP
  runs with `SAP_AUTH_MODE=disabled` on loopback.

### Browser access and CORS

The browser talks to SAP directly using `SAP_BASE_URL`, including preflighted
`Authorization` requests and model-proxy downloads. SAP's API router wraps its routes in
`CorsLayer::very_permissive()` (PR #123), mirroring the requesting origin and headers, so
no relay or extra browser-facing URL is needed. WebSocket upgrades are not CORS
preflighted; SAP's live-ticket origin binding remains their enforcement point.

For a remote SAP, point `SAP_BASE_URL` at an HTTPS deployment that includes the same CORS
behavior. The browser receives the SAP key because it calls the client SDK directly. This
is safe only for a trusted local tool; do not expose this app to other users.

## Local SAP stack

Use an existing SAP instance, or bring up the repository's Compose stack. These commands
assume the repository root and Docker access to the SAP service ports.

1. Follow [First-time credential setup](../../docs/platform-deployment.md#first-time-credential-setup)
   to bootstrap a sysadmin, create a tenant/app, allow the `local` destination, and mint an
   app key and a worker key. Put the app key in `SAP_API_KEY`.
2. Fetch weights with `scripts/fetch-models.sh` if you want the ASR/diarization model
   services.
3. Start the API, worker, and model services. The override file mounts the on-device model
   manifest and adds a cache for model downloads:

```bash
SAP_ROLES=api,worker SAP_WORKER_KEY="$WORKER_KEY" \
docker compose -f docker/platform-compose.yml -f apps/demo/sap.override.yml \
  --env-file docker/env/full.env \
  --profile asr --profile diarization \
  up -d --build
```

Add `--profile tts` only if you also want TTS services; they are not used by this app.
See [platform deployment](../../docs/platform-deployment.md) for GPU variants, internal
tokens, and bootstrap details.

- Diarization and known-speaker matching only run when the SAP deployment has the
  diarization/embedding service configured. The app does not pretend to toggle deployment
  capabilities.
- Live provisional text never includes diarization or known-speaker labels; those arrive
  with the final transcript after finalization.
- On-device model files are fetched through SAP's authenticated model proxy. SAP needs the
  model manifest/cache configuration from `sap.override.yml`; the first download of a model
  also needs network access to the pinned upstream URLs. Weights are not committed here.

### On-device models included

The workbench currently bundles **Cactus Whistle** (`cactus-needle`, ~17 MB) because its
browser build works through Next/Turbopack without Node-only imports. The SDK also lists
Moonshine and Parakeet adapters, but those are hidden by this app: their published browser
bundles pull Node branches (`module`, `worker_threads`) that fail the Next client build.
The demo still exercises the SDK's local-model registry, model proxy, checksum
verification, draft streaming, and server fallback through Cactus Whistle.

## Using the app

### Workbench

Pick an input path, configure the final options, and start:

- **Live** streams the microphone through the SDK. Choose **Server** or **On-device**
  drafts. An on-device model is downloaded/loaded before capture; if loading fails the run
  records the fallback and uses server drafts. While recording, the SDK may also switch to
  server drafts on lag/error. Stop finalizes and moves the run to SAP's final queue.
- **Record then process** records a local clip. Stopping starts a background upload through
  the recordings chunk path and immediately frees the microphone for another capture. Only
  the final transcript is produced.
- **Upload file** uploads directly through the async audio API, then the Next server creates
  the SAP job using the server SDK. You can launch several uploads at once.

Only one microphone capture can run at a time. Earlier final processing never blocks a new
run. Closing the tab stops any capture or upload in progress; leaving the Workbench page
for another in-app page finalizes an active live capture and discards a clip before it was
uploaded. Already-submitted jobs continue in SAP. Active captures and uploads heartbeat
the run; one that never reached an SAP job and has had no browser update for 30 minutes is
shown as failed because its capture/upload was interrupted.

### Runs and run detail

`Runs` polls active runs and reconciles them with SAP. `Run detail` shows the final
transcript, requested configuration, SAP ids, event timeline, observed measurements, and
cost estimate. Active final completion times come from polling and are labelled coarse.

### Speakers

Create a SAP speaker, then record a short 16 kHz mono WAV snippet or upload one. Snippets
are sent through the client SDK speaker API. Select speakers on a run to test
known-speaker matching. This is SAP's matching/enrolment flow, not independent 1:1
verification.

### Voice lab

`/voice` exercises the client SDK voice session and React hooks end to end:

- Choose **On-device** (local tinyasr; works without a SAP server) or **SAP
  server** transcription. The demo serves the tinyasr wasm runtime from its
  local `/api/voice-assets/[name]` route and runs the local engine directly
  (no worker) so local-only operation works without a prior SDK build or SAP
  server. A server session with a wake phrase automatically loads a local wake
  detector so pre-wake audio never reaches SAP; if a local detector is
  unavailable, configuration fails explicitly.
- Prepare a session with optional wake phrase and quiet period, then Start.
  Mode buttons switch push-to-talk, conversation and always-on on the same
  microphone stream without asking for permission again; changing source/wake
  settings requires releasing and preparing again.
- The page shows microphone on/muted, wake waiting/awake/listening state,
  transcript/turn history, interruptions, wake events, and live measurement
  counters (wake attempts/detections/false accepts/misses, latency, timers,
  buffers, listeners, tracks). Buttons record manual wake false accepts and
  misses for measurement runs; optional **Reply aloud** uses browser
  `speechSynthesis` (which carries a network/privacy caveat).
- Mobile browser background tabs are suspended; reliable background listening
  needs a desktop or native app. See
  [the voice measurement runbook](../../docs/voice-measurement-runbook.md) for
  the manual device measurement checklist. Automated checks use synthetic
  frames and fake streams; no physical-device measurements are reported by
  this app's unit tests.

### Settings and cost estimates

Rates are optional non-negative prices per captured-audio minute:

- final audio submitted to SAP final processing;
- audio covered by server live transcription;
- audio drafted on-device.

Blank means unpriced; `0` means free. Costs are recalculated at view time from stored
measurements, so every comparison uses today's rates. They are coarse proxies, not SAP
compute usage, GPU seconds, or a provider bill.

### Compare

Select completed runs to see requested configuration, outcomes, measurements, and estimated
costs side by side. Cells that differ from another selected run are highlighted.

## Data and security

Demo Postgres stores runs, run events, transcript snapshots, remembered speaker metadata,
and settings. Audio is never stored there; uploaded audio goes directly to SAP.

There is no app login. SAP credentials live in server environment variables and are given
to the browser only through the same-origin `/api/config` response so the client SDK can
talk to SAP. Do not log or expose that endpoint beyond a trusted local machine.

## Verification

```bash
bun run --cwd apps/demo test
# Database-backed repository and reconciliation tests:
TEST_DATABASE_URL=postgres://demo:demo@localhost:55432/demo bun run --cwd apps/demo test
bun run --cwd apps/demo typecheck
bun run --cwd apps/demo build
bun run --cwd apps/demo db:migrate
docker compose -f apps/demo/docker-compose.yml config
```

Unit tests cover feature validation, policy conversion, cost arithmetic, timing
derivation, voice-lab settings/metrics helpers, and reconciliation state mapping without
infrastructure. Database tests are skipped unless `TEST_DATABASE_URL` is set and cover
repositories, stale-run handling, and concurrent reconciliation. Microphone, model
download, and live SAP flows require a running SAP stack and a real browser; use the
checklist below.

Voice lab manual checklist:

1. Open `/voice`, keep **On-device**, prepare and start; verify microphone
   indicator turns on and one permission prompt covers all three modes.
2. Switch push-to-talk/conversation/always-on and confirm no second
   `getUserMedia` prompt; exercise hold-to-talk and cancel.
3. Set a wake phrase, wait for non-matching speech (no transcript/turn/upload
   in local detector + server mode), then say the phrase and a follow-up turn;
   verify quiet period returns to waiting and stops spoken output.
4. Mute and confirm the microphone track stops and the indicator shows muted;
   unmute and verify listening returns.
5. Compare measurement counters against the manual device runbook.

Manual checklist:

1. Start a server-drafted live run, confirm provisional text, stop, and see final
   diarization/speaker labels on the run page.
2. Start an on-device live run for Cactus Whistle; confirm download progress, local drafts,
   and fallback reporting if the model proxy is unavailable.
3. Start a record-then-process run, stop it, immediately start a second capture, and confirm
   both reach final state.
4. Upload two files back to back and confirm both jobs run independently.
5. Enrol a speaker with a recorded snippet, run a known-speaker match, and compare resolved
   names against an unmatched run.
6. Change rates in Settings and confirm estimates on old runs and Compare recalculate.
7. Reload after submission and confirm unfinished runs reattach by stored SAP ids.

## Implementation notes

- The browser SDK is imported from workspace source via a TypeScript path alias so it does
  not require a prior package build. The server SDK resolves its workspace source entry.
- Next sets COOP/COEP (`credentialless`) so Moonshine-style SharedArrayBuffer runtimes can
  work if enabled later. SAP's API CORS layer must be present on the target deployment.
- The design and plan live at
  `docs/superpowers/specs/2026-12-28-recording-workbench-design.md` and
  `docs/superpowers/plans/2026-12-28-recording-workbench.md`.
