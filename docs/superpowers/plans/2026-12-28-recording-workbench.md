# Recording Workbench Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `apps/demo`, a local Next.js workbench that runs SAP recording experiments independently, shows their transcripts/timings, and estimates coarse costs.

**Architecture:** The browser talks directly to SAP through the workspace client SDK; Next route handlers use the workspace server SDK for authoritative reconciliation and job creation, and Drizzle for the demo's own Postgres. SAP owns queues, audio, and processing. There is no app worker, audio proxy, or login.

**Tech Stack:** Bun workspace, Next.js App Router, React, strict TypeScript, Tailwind/shadcn/ui, Drizzle ORM + `postgres`, zod, workspace `@sam-audio/client-sdk` and `@sam-audio/server-sdk`, Docker Compose (Postgres only).

**Spec:** `docs/superpowers/specs/2026-12-28-recording-workbench-design.md`

## Global Constraints

- Only workspace SAP SDK packages; never published SAP npm packages.
- No SAP server or workspace SDK changes unless a verified blocker requires one.
- Single-user local tool; no authentication on the app itself. Never log the SAP key.
- SAP owns audio, processing, and queue concurrency. Audio is never stored in the demo database.
- On-device model assets come through SAP's model proxy; weights are not committed.
- Cost rates are nullable: blank means unpriced, `0` means free. Costs are derived, never stored.
- Chromium is the primary browser. Unsupported browser/deployment features must explain themselves.

## Review Focus

- Double submission or a second run starting while the prior capture is still stopping.
- Closing/reloading after submission: reconciling from SAP ids without duplicating jobs/events.
- Invalid combinations (local drafts on async, speaker matching without speakers, blank vs zero rates).
- On-device load failure or runtime fallback: local and server handled durations must not double count.
- SAP unavailable or unauthorized during reconciliation: saved run data remains readable and the error is visible.

---

### Task 1: Scaffold the Next app and local infrastructure

**Files:**

- Modify: `package.json` (add `apps/*` workspace)
- Create: `apps/demo/package.json`, `next.config.ts`, `tsconfig.json`, `postcss.config.mjs`, `components.json`, `.env.example`, `.gitignore`
- Create: `apps/demo/docker-compose.yml`, `apps/demo/README.md` (skeleton)
- Auto-generate: `apps/demo/src/app/layout.tsx`, `page.tsx`, global styles, shadcn primitives

**Interfaces:**

- Produces package scripts: `dev`, `build`, `start`, `test`, `typecheck`, `lint`, `db:generate`, `db:migrate`.
- Demo env: `DATABASE_URL`, `SAP_BASE_URL`, `SAP_API_KEY` (empty when SAP auth is disabled).

- [ ] Add `apps/*` to root workspaces and scaffold with Bun (`bunx create-next-app@16.5.3 apps/demo --ts --tailwind --app --src-dir --use-bun --no-eslint --import-alias "@/*"`), then align Next/React/TypeScript/Tailwind versions with the root catalog and run `bun install`.
- [ ] Add `drizzle-orm`, `postgres`, `zod`, `drizzle-kit`, and workspace SDK dependencies. Add `workspace:*` for both SDKs.
- [ ] Initialize shadcn non-interactively and add only the primitives the pages use (button, card, input, label, select, switch, tabs, badge, table, textarea, separator, progress, alert, dialog, checkbox, sonner).
- [ ] Add `apps/demo/docker-compose.yml` with Postgres 16, port `55432`, named volume, healthcheck. Add `.env.example` with `DATABASE_URL=postgres://demo:demo@localhost:55432/demo`, `SAP_BASE_URL=http://localhost:8080`, optional `SAP_API_KEY`.
- [ ] Verify `bun run --cwd apps/demo build` succeeds and `docker compose -f apps/demo/docker-compose.yml config` is valid.

### Task 2: Domain model, feature validation, policy conversion, and cost arithmetic

**Files:**

- Create: `apps/demo/src/lib/domain.ts` (shared types, run modes/statuses, feature config + zod schemas)
- Create: `apps/demo/src/lib/analytics.ts` (metrics, rates, cost calculation, duration attribution)
- Test: `apps/demo/src/lib/domain.test.ts`, `apps/demo/src/lib/analytics.test.ts`

**Interfaces:**

- `RunConfig = { mode: "live" | "record-upload" | "file-upload"; draftSource: "server" | "local" | "none"; localModelId?: string; language?: string; minSpeakers?: number; maxSpeakers?: number; speakerIds: string[]; speakerMatchThreshold?: number }`.
- `RunStatus = "preparing" | "recording" | "uploading" | "queued" | "processing" | "ready" | "partial" | "failed" | "cancelled"`.
- `validateRunConfig(config, availableSpeakerIds): { ok: true; value: RunConfig } | { ok: false; errors: Record<string, string> }`.
- `buildPolicy(config): TranscribePolicy`; only include defined fields; speaker ids only when non-empty.
- `RunMetrics = { audio?: { durationMs?: number; bytes?: number; channels?: number; mediaType?: string }; handling?: { finalAudioMs?: number; serverLiveAudioMs?: number; localDraftAudioMs?: number }; localDraft?: { modelId?: string; loadMs?: number; fallbackAt?: string; fallbackReason?: string; draftCount?: number; lastDraftAt?: string } }`.
- `CostRates = { currency: string; finalAudioMinute: number | null; liveAudioMinute: number | null; localDraftMinute: number | null }`.
- `calculateCost(metrics, rates): { items: CostItem[]; total: number | null }`; positive quantities with a null rate make `total` null; zero quantities need no rate.
- `splitLiveAudio(startedAt, fallbackAt, stoppedAt): { localDraftAudioMs; serverLiveAudioMs }`; server mode attributes everything to server, local-only to local, fallback splits at the transition without overlap.

- [ ] Write tests for mode/draft validation, policy omission rules, blank vs zero rates, partial pricing, currency-free arithmetic, and all three live duration cases.
- [ ] Run `bun test src/lib` and confirm the tests fail before implementation.
- [ ] Implement the two modules and confirm tests pass.

### Task 3: Drizzle schema, migrations, and repositories

**Files:**

- Create: `apps/demo/drizzle.config.ts`, `apps/demo/src/lib/db/schema.ts`, `src/lib/db/index.ts`, `src/lib/db/migrate.ts`, `src/lib/db/runs.ts`
- Generate: `apps/demo/drizzle/*.sql` + meta
- Test: `apps/demo/src/lib/db/runs.test.ts` (pure mapping/merge helpers; database integration is exercised by the local setup)

**Interfaces:**

- Tables: `runs`, `run_events`, `speakers`, `settings`.
- `createRun(input)`, `getRun(id)`, `listRuns()`, `updateRunProgress(id, patch)`, `addRunEvent(id, event)`, `saveReconciledRun(id, snapshot)`, `getSettings()`, `saveSettings(rates)`, `listSpeakers()`, `upsertSpeaker(meta)`, `deleteSpeakerRow(id)`, `updateSpeakerSampleCount(id, count)`.
- `mergeRunMetrics(current, patch)` deep-merges known metric groups without dropping prior measurements.

- [ ] Write failing tests for metric merging and event/state normalization helpers.
- [ ] Define the schema with uuid ids, jsonb config/metrics/transcript/event data, timestamps, and foreign keys; add the repository functions.
- [ ] Run `bun run --cwd apps/demo db:generate`, start the demo Postgres, and run `db:migrate`; verify tables exist.
- [ ] Confirm tests pass.

### Task 4: SAP gateway and app API routes

**Files:**

- Create: `apps/demo/src/lib/server/sap.ts` (server SDK client, health, create job, read recording + transcript)
- Create: `apps/demo/src/lib/server/reconcile.ts` (fake-able gateway, map SAP state to run status/events, reconcile active runs)
- Create: `apps/demo/src/app/api/config/route.ts`, `api/health/route.ts`, `api/runs/route.ts`, `api/runs/[id]/route.ts`, `api/runs/[id]/job/route.ts`, `api/settings/route.ts`, `api/speakers/route.ts`, `api/speakers/[id]/route.ts`
- Test: `apps/demo/src/lib/server/reconcile.test.ts`

**Interfaces:**

- Server gateway: `{ createJob(audioId, policy); getRecording(id); getTranscript(id); getHealth() }` implemented with `createSapClient`.
- `reconcileRun(run, gateway, now)` handles missing ids, recording ready/partial/failed, job queued/running/succeeded/failed, terminal idempotency, and gateway errors without erasing saved data.
- `POST /api/runs` validates config and creates `preparing` run. `GET /api/runs` reconciles active runs (`queued`/`processing`) and returns rows.
- `PATCH /api/runs/[id]` accepts only: SAP recording/job ids, client transitions to `recording`/`uploading`/`processing`/`failed`/`cancelled`, metric patches, events, error. Terminal ready/partial state comes from reconciliation.
- `POST /api/runs/[id]/job` accepts `{ audioId, recordingId, audio }`; creates the SAP job via server SDK, records submission, returns the run. It must not create a second job when one already exists.
- `GET /api/config` returns URL, optional key, model descriptors (ids/names/languages) needed by the browser. Never log the key.
- `GET /api/health` reports server SDK health and SAF configuration presence without exposing the key.
- Settings and speaker directory routes use zod validation.

- [ ] Write failing reconciliation tests: processing→ready, partial/failed, job failure, terminal run unchanged, SAP error preserves snapshot, no duplicate job creation.
- [ ] Implement the gateway, reconciliation, and routes; pass tests.
- [ ] Check route handlers return JSON errors with useful status codes.

### Task 5: Browser SDK plumbing, workbench matrix, and live recording

**Files:**

- Create: `apps/demo/src/lib/client/sap.ts` (fetch config; build `SdkTransport`, `RecordingsClient`, `AsyncJobsClient`, `SpeakersClient`)
- Create: `apps/demo/src/lib/client/local-model.ts` (proxy asset resolver, load selected built-in model + metrics, wrap provider to time drafts)
- Create: `apps/demo/src/lib/client/runs.ts` (app API client, run creation/update helpers, active-run polling hook)
- Create: `apps/demo/src/app/page.tsx` + components for workbench form and live recorder
- Create: `apps/demo/src/components/audio-visualizer.tsx` (adapted Agents UI bar visualizer driven by an audio analyser, not LiveKit)
- Create: `apps/demo/src/components/transcript-view.tsx` (timed utterances, speakers, words, provisional mode)

**Interfaces:**

- Live start flow: create run (`preparing`) → if local model, load with progress and cancel → create `LiveRecordingController` with loader-wrapped provider → record/save SAP recording id/events → stop/finalize → PATCH processing with durations/metrics. Load failure proceeds with server drafts and records the fallback reason.
- Local drafts collected through the wrapped provider are shown live; server transcript updates replace them after fallback/server mode.
- Workbench Start is never disabled by earlier processing. Only a currently active microphone capture prevents another capture; file uploads remain available.

- [ ] Build the form from validated config; hide draft choices in async modes and disable speaker controls when none exist.
- [ ] Implement live recording, model preload/progress/cancel, state updates, timing events, and finalization without blocking the form.
- [ ] Add the Agents UI-derived visualization and transcript rendering; verify `typecheck`.
- [ ] Add focused tests for any pure live-timing/state helpers.

### Task 6: Async recording, direct upload, queue views, and run detail

**Files:**

- Create: `apps/demo/src/lib/client/record-clip.ts` (SDK capture into a Blob, duration probe)
- Create: components/hooks for captured-clip upload and direct file upload
- Create: `apps/demo/src/app/runs/page.tsx`, `apps/demo/src/app/runs/[id]/page.tsx`, run list/detail components, analytics panel
- Create: `apps/demo/src/components/analytics-panel.tsx`

**Interfaces:**

- Record then process: SDK capture → `RecordingsClient.create({ source: "upload" })` → `createUploader` → upload/finalize → PATCH processing. It exposes progress and allows another run as soon as capture stops.
- Direct upload: probe duration → `AsyncJobsClient.uploadAudio` → save ids → `POST /api/runs/[id]/job` → server creates job. No client job creation.
- Queue/list polling refreshes active runs; run detail polls independently and shows live provisional then reconciled final transcript, event timeline, errors, metrics, and estimate.
- Analytics shows observed durations, model provenance, local draft info, and priced/unpriced cost line items with an explicit estimate note.

- [ ] Implement recording and upload flows with failure handling and no duplicate submissions.
- [ ] Implement runs list and run detail polling; refreshing after submission must reattach by stored IDs.
- [ ] Verify two uploads can run together and a second capture can start after the first stops while processing continues.
- [ ] Typecheck and build.

### Task 7: Speakers, comparison, settings, and local SAP setup docs

**Files:**

- Create: `apps/demo/src/app/speakers/page.tsx`, `src/app/compare/page.tsx`, `src/app/settings/page.tsx`, their client components, and `src/lib/client/wav.ts` (16 kHz mono WAV capture/encode helpers)
- Modify: `apps/demo/README.md` and, only if needed, `docker/platform-compose.yml` for model manifest/cache wiring
- Create: `docs/discoveries/<date>-recording-workbench.md`

**Interfaces:**

- Speakers: create via client SDK, persist directory via `/api/speakers`; record/upload WAV → `addSample` → save count; delete sample/speaker in SAP and directory.
- Compare: choose completed runs; show differing requested config, outcomes, key metrics, and costs with current rates.
- Settings: edit currency and three nullable rates; show connection status from `/api/health`.
- README: prerequisites, demo Postgres start/migrate/dev, SAP Compose API+worker+models+model manifest (or remote URL), Chromium caveat, security boundary, and a manual verification checklist for every mode, speaker flow, concurrency, fallback, and cost recalc.

- [ ] Implement speaker capture/upload and directory refresh.
- [ ] Implement compare and settings.
- [ ] Document exact local commands and verify them as far as the environment allows.
- [ ] Complete the visual pass with shadcn + adapted Agents UI and check the app at desktop widths.

### Task 8: Verification and handoff

- [ ] Run demo tests, typecheck, build, and Docker Compose config validation.
- [ ] Start the demo Postgres, apply migrations, and run the app; verify pages load without a live SAP where possible, and verify SAP-backed paths if the stack is available.
- [ ] Review the diff for secrets, accidental audio storage, blocking behavior, and unhandled empty data.
- [ ] Record non-obvious discoveries in a new discovery file, then commit atomically with a Conventional Commit and push per repo instructions.
