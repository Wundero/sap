# Phase 09: Admin Dashboard + API (Parallel Track)

**Goal**: Next.js + tRPC + Drizzle + better-auth dashboard. Features: view current jobs (status, pipeline stage, start time, ETA), analytics charts, service configuration management. Deployed as Dockerfile in same cluster.

**Dependencies**: Phase 01 (monorepo workspace, Postgres migrations). Independent of Phases 02-08.

## Tech Stack

- **Scaffolding**: `better-t-stack` (Next.js + tRPC + better-auth + drizzle + oxlint + turborepo)
- **Framework**: Next.js 14+ (App Router)
- **API Layer**: tRPC (typesafe RPC between dashboard and admin API)
- **Auth**: better-auth (email/password + optional OAuth)
- **Database**: PostgreSQL (same instance as audio data — Phase 01 schema)
- **ORM**: Drizzle (with drizzle-kit for migrations)
- **UI**: Tailwind CSS + shadcn/ui (comes with better-t-stack)
- **Charts**: Recharts or Tremor
- **Package Manager**: bun
- **Deployment**: Multi-stage Dockerfile → docker-stack

---

## Detailed Tasks

### Task 1: Scaffold with better-t-stack and integrate into monorepo
- **WHERE**: `admin/` (entire directory)
- **HOW**:
  - Run scaffolding command: `bun create better-t-stack@latest sap-admin --frontend next --backend self --runtime none --api trpc --auth better-auth --payments none --database postgres --orm drizzle --db-setup none --package-manager bun --no-git --web-deploy docker --server-deploy none --install --addons oxlint turborepo --examples none`
  - Move scaffolded output into `admin/` within the monorepo at `/home/sam/repos/sap/admin/`
  - Update root `package.json` workspaces to include `"admin"` (should already be in `"packages/*"` or add explicit)
  - Update root `turbo.json` to include admin tasks
  - Remove any `.git` directory from scaffolded output
  - Copy any existing `.env.example` from scaffold into admin
  - Set `DATABASE_URL` to point to the same Postgres instance from Phase 01
  - Run `bun install` from repo root
- **Category**: `quick` | **Skills**: [`frontend`, `programming`]
- **Verify**: `bun install` succeeds; `turbo dev --filter @sap/admin` starts Next.js dev server; opens on localhost; tRPC panel available at `/api/trpc`

### Task 2: Drizzle schema — SAP domain tables
- **WHERE**: `admin/packages/db/schema/` (or `admin/server/db/schema/` depending on scaffold structure)
- **HOW**:
  - Create Drizzle schema files matching the Postgres tables from Phase 01 `migrations/002_sap_schema.sql`:
    - `jobs.ts`: `jobs` table — `jobId: uuid().primaryKey().defaultRandom()`, `status: varchar({ length: 32 }).notNull().default('pending')`, `requestJson: jsonb().notNull()`, `webhookUrl: text()`, `createdAt: timestampTz().defaultNow().notNull()`, `completedAt: timestampTz()`, `errorMessage: text()`, `resultJson: jsonb()`
    - `job-stages.ts`: `jobStages` table — `jobId: uuid().references(() => jobs.jobId)`, `stageName: varchar({ length: 64 }).notNull()`, `status: varchar({ length: 32 }).notNull().default('pending')`, `startedAt: timestampTz()`, `completedAt: timestampTz()`, `attemptCount: integer().default(0)`, `errorMessage: text()` — composite PK `(jobId, stageName)`
    - `speakers.ts`: `speakerEnrollments` table — `speakerId: uuid().primaryKey().defaultRandom()`, `userId: varchar({ length: 256 }).notNull()`, `displayName: varchar({ length: 256 })`, `createdAt: timestampTz().defaultNow().notNull()`
    - `samples.ts`: `speakerSamples` table — `sampleId: uuid().primaryKey().defaultRandom()`, `speakerId: uuid().references(() => speakerEnrollments.speakerId)`, `embedding: customType({ dataType: 'vector(512)', fromDriver: ..., toDriver: ... })` — use pgvector drizzle integration, `audioPath: text().notNull()`, `confidence: real()`, `createdAt: timestampTz().defaultNow().notNull()`
    - `config.ts`: `serviceConfig` table — `key: varchar({ length: 128 }).primaryKey()`, `value: jsonb().notNull()`, `updatedAt: timestampTz().defaultNow().notNull()`
  - Define relations: `jobs` has many `jobStages`, `speakerEnrollments` has many `speakerSamples`
  - Export all tables from schema index
- **Category**: `unspecified-high` | **Skills**: [`programming`, `frontend`]
- **Verify**: `bunx drizzle-kit push` against local Postgres; `\d jobs` shows matching columns; relations work in Drizzle queries

### Task 3: tRPC routers — jobs, analytics, config
- **WHERE**: `admin/server/api/routers/jobs.ts`, `admin/server/api/routers/analytics.ts`, `admin/server/api/routers/config.ts`, `admin/server/api/root.ts`
- **HOW** (TDD — write router tests first with test DB):
  - `jobs.ts`:
    - `jobs.list`: Protected query. Input: `{ limit?: number, offset?: number, status?: string }`. Returns paginated job list with status, stage progress (last completed stage), start time, ETA (estimated remaining from historical averages). Ordered by `created_at` DESC.
    - `jobs.get`: Protected query. Input: `{ jobId: string }`. Returns full job detail including all stage statuses, request params, result (if completed).
    - `jobs.segments`: Protected query. Input: `{ jobId: string }`. Returns segments from completed job `result_json`.
  - `analytics.ts`:
    - `analytics.summary`: Protected query. Returns: total jobs today, completion rate, avg processing time, escalation rate (% jobs with any escalated segments), QA flag rate.
    - `analytics.throughput`: Protected query. Input: `{ from: Date, to: Date, granularity: 'hour' | 'day' }`. Returns time-series: jobs submitted, jobs completed, avg latency per interval.
    - `analytics.errors`: Protected query. Returns: top error messages, error count by stage.
    - `analytics.escalations`: Protected query. Returns: escalation rate over time, avg confidence before/after escalation.
  - `config.ts`:
    - `config.getAll`: Protected query. Returns all config key-value pairs.
    - `config.get`: Protected query. Input: `{ key: string }`. Returns single config value.
    - `config.set`: Protected mutation (admin only). Input: `{ key: string, value: any }`. Upserts config. Writes to `service_config` table AND generates/updates mounted config file (`docker/config/` symlink or direct write — depends on deployment).
  - `root.ts`: Merge all routers.
- **Category**: `unspecified-high` | **Skills**: [`programming`, `frontend`]
- **Verify**: `bun test` for all routers — test CRUD operations, auth guards, pagination. All tests pass.

### Task 4: Dashboard pages — Jobs list + detail
- **WHERE**: `admin/app/(dashboard)/jobs/page.tsx`, `admin/app/(dashboard)/jobs/[id]/page.tsx`, `admin/components/jobs/jobs-table.tsx`, `admin/components/jobs/job-detail.tsx`
- **HOW**:
  - `jobs/page.tsx`: Server component fetching `jobs.list` via tRPC. Render `JobsTable` component.
  - `jobs-table.tsx`: Client component. Columns: Job ID (truncated, link to detail), Status (badge: green=completed, yellow=processing, red=failed, gray=pending), Stage (current/max, e.g. "3/8 — Align-Merge"), Started (relative time), ETA (countdown/— if unknown), Actions (view detail button). Pagination controls. Filter by status dropdown. Auto-refresh every 10s for active jobs.
  - `jobs/[id]/page.tsx`: Server component fetching `jobs.get` + `jobs.segments`. Render `JobDetail` component.
  - `job-detail.tsx`: Client component. Sections:
    - Header: Job ID, status badge, created time, completed time, webhook URL
    - Pipeline visualization: 8-stage progress bar (preprocess→finalize), each stage colored by status (pending/gray, active/blue, done/green, failed/red). Current stage pulsing.
    - Stage detail cards: per stage: status, start time, duration, attempt count, error message (if failed)
    - Result (if completed): Segment table with start, end, speaker, language, text, confidence, escalated flag, QA score, `flagged_for_review`
    - Hypotheses view (for escalated segments): expandable rows showing primary/secondary/tertiary texts
- **Category**: `visual-engineering` | **Skills**: [`frontend`, `visual-qa`]
- **Verify**: `bun test` (component render tests); `playwright` e2e: navigate to jobs list → see entries → click job → see detail with pipeline progress → see segment breakdown. Screenshot for visual-qa.

### Task 5: Analytics charts
- **WHERE**: `admin/app/(dashboard)/analytics/page.tsx`, `admin/components/charts/throughput-chart.tsx`, `admin/components/charts/escalation-chart.tsx`, `admin/components/charts/latency-histogram.tsx`, `admin/components/charts/error-pie.tsx`
- **HOW**:
  - `analytics/page.tsx`: Server component. Dashboard layout with configurable date range picker.
  - Charts (client components, using Recharts):
    - `throughput-chart.tsx`: Dual-axis line chart — jobs submitted vs completed over time. Area fill.
    - `escalation-chart.tsx`: Stacked bar — non-escalated vs escalated (width=1) vs escalated (width=2) over time. Trend line for escalation rate %.
    - `latency-histogram.tsx`: Bar chart — processing time buckets (0-30s, 30-60s, 1-2m, 2-5m, 5m+). Grouped by escalation width.
    - `error-pie.tsx`: Pie/donut chart — error distribution by stage. Legend.
  - Responsive: charts resize, mobile-friendly layout.
  - Loading states: skeleton placeholders while data loads.
  - Empty states: "No data yet" with helpful message.
- **Category**: `visual-engineering` | **Skills**: [`frontend`, `visual-qa`]
- **Verify**: `playwright` screenshots of all charts with test data; visual-qa review for color contrast, readability, responsive behavior

### Task 6: Service configuration management UI
- **WHERE**: `admin/app/(dashboard)/config/page.tsx`, `admin/components/config/config-form.tsx`
- **HOW**:
  - `config/page.tsx`: Protected page (admin role required). Fetch all config via `config.getAll`.
  - `config-form.tsx`: Client component. Editable form with fields:
    - `escalation_threshold` (float, 0-1, slider + input)
    - `qa_flag_threshold` (float, 0-1, slider + input)
    - `max_http_wait_seconds` (integer, seconds, input)
    - `rag.external_api.default_cache_ttl_seconds` (integer, seconds, input)
    - `enrollment_confidence_floor` (float, 0-1)
    - `enrollment_sample_cap` (integer, 1-100)
  - Each field: label, description, current value, validation, save button (per-field or form-level).
  - On save: call `config.set` mutation. Show success/error toast.
  - Audit log: show last modified timestamp per key.
  - Note: config changes may require service restart to take effect — show warning banner.
- **Category**: `visual-engineering` | **Skills**: [`frontend`, `security-review`]
- **Verify**: `playwright` e2e: navigate to config → edit `escalation_threshold` → save → confirm value persisted in DB; reload page → value persists

### Task 7: Auth (better-auth) + protected routes
- **WHERE**: `admin/server/auth.ts`, `admin/app/(auth)/login/page.tsx`, `admin/app/(auth)/register/page.tsx`, `admin/app/(dashboard)/layout.tsx`
- **HOW**:
  - Configure better-auth with Postgres adapter (same DB). Email/password provider. Optional: Google OAuth.
  - Create auth middleware: wrap tRPC context with session. Protected procedures use `protectedProcedure` that validates session.
  - `login/page.tsx`: Email + password form. OAuth buttons (if configured).
  - `register/page.tsx`: Email + password + confirm password. Validates email format, password strength (min 8 chars, 1 uppercase, 1 number).
  - `(dashboard)/layout.tsx`: Server component that checks auth session. Redirect to login if unauthenticated.
  - Role-based access: admin role required for config mutations (extend better-auth user model with roles).
  - Session management: cookies, remember-me option, session expiry configurable.
- **Category**: `unspecified-high` | **Skills**: [`frontend`, `security-review`]
- **Verify**: `bun test` auth unit tests; `playwright` e2e: visit dashboard → redirected to login → register → login → dashboard accessible → config page requires admin role

### Task 8: Admin Dockerfile + compose integration
- **WHERE**: `admin/Dockerfile`, update `docker/docker-compose.yml`, update `docker/docker-stack.yml`
- **HOW**:
  - `admin/Dockerfile`: Multi-stage:
    1. Builder: `oven/bun:latest` — `bun install --frozen-lockfile`, `bun run build` (Next.js standalone output)
    2. Runner: `oven/bun:latest-slim` — COPY standalone output, `ENV NODE_ENV=production`, `EXPOSE 3000`, `CMD bun run start`
    - Healthcheck: `curl -f http://localhost:3000/api/health || exit 1`
  - Compose integration: Add `admin` service to `docker-compose.yml`:
    ```yaml
    admin:
      build: ../admin
      ports: ["3000:3000"]
      environment:
        DATABASE_URL: postgresql://sap:sap_dev@postgres:5432/sap
        BETTER_AUTH_SECRET: ${BETTER_AUTH_SECRET:-dev-secret-change-me}
      depends_on: [postgres]
      healthcheck:
        test: ["CMD", "curl", "-f", "http://localhost:3000/api/health"]
    ```
  - Stack integration: Same but with swarm configs for secrets.
- **Category**: `quick` | **Skills**: [`frontend`, `programming`]
- **Verify**: `docker build -t sap-admin admin/`; `docker compose -f docker/docker-compose.yml up admin`; `curl localhost:3000` returns dashboard HTML

### Task 9: Admin API health endpoint
- **WHERE**: `admin/app/api/health/route.ts`
- **HOW**: Simple `GET /api/health` → `{ status: "ok", timestamp: ISO string }`. Checks DB connectivity via drizzle (query `SELECT 1`). Returns 503 if DB down.
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `curl localhost:3000/api/health` returns 200; stop Postgres → returns 503

### Task 10: Dashboard E2E tests
- **WHERE**: `admin/tests/e2e/dashboard.spec.ts` (Playwright)
- **HOW**:
  - Seed test data (jobs in various states) via tRPC or direct DB insert
  - Test flows:
    1. Login → dashboard home → jobs list visible
    2. Jobs list → click job → detail page with pipeline progress
    3. Analytics page → charts render with data
    4. Config page → edit value → save → reload confirms
    5. Unauthenticated → redirected to login
    6. Non-admin → config mutations rejected
- **Category**: `deep` | **Skills**: [`frontend`, `visual-qa`]
- **Verify**: `bunx playwright test` all specs pass; screenshots captured for visual regression

---

## Acceptance Criteria

- [ ] Dashboard loads at `localhost:3000` with full Next.js + tRPC stack
- [ ] Jobs page: lists all jobs from Postgres with status, stage, ETA, start time
- [ ] Job detail page: shows full pipeline progress (8 stages), stage timing, segment breakdown
- [ ] Analytics page: charts render with throughput, escalation rate, latency histogram, error distribution
- [ ] Config page: view and edit service configuration; values persist to Postgres
- [ ] Auth: login/register works; dashboard routes protected; admin role enforced for config
- [ ] Admin Dockerfile builds and runs; `docker compose up admin` works
- [ ] Health endpoint returns DB connectivity status
- [ ] E2E Playwright tests pass all scenarios
- [ ] All tRPC router tests pass via `bun test`

---

## Commit Strategy

Branch: `phase-09-admin`

Atomic commits:

1. `chore(admin): scaffold better-t-stack and integrate into monorepo`
2. `feat(admin): add Drizzle schema for SAP domain tables`
3. `feat(admin): add tRPC routers for jobs, analytics, and config`
4. `feat(admin): add jobs list and detail dashboard pages`
5. `feat(admin): add analytics charts (throughput, escalation, latency, errors)`
6. `feat(admin): add service configuration management UI`
7. `feat(admin): add better-auth authentication with protected routes`
8. `feat(admin): add Dockerfile and compose integration`
9. `feat(admin): add health check endpoint`
10. `test(admin): add E2E Playwright test suite`


---

## Live Dashboard Features (PRD: live transcripts §7-8)

### Task 11: Live sessions monitoring page
- **WHERE**: `admin/app/(dashboard)/live/page.tsx`, `admin/components/live/sessions-table.tsx`, `admin/server/api/routers/live.ts`
- **HOW**:
  - tRPC router `live`: `live.sessions.list` (paginated, filter by state: open/closed/expired), `live.sessions.get(id)` (detail with recording info, channel stats), `live.sessions.stats` (active count, total today, avg session duration)
  - `live/page.tsx`: Active sessions table with columns: Session ID, State (badge), Started (relative), Duration, Language routing (fast/fallback), Chunks received, Recording size. Auto-refresh 5s for open sessions.
  - Session detail: recording file path, submit-for-processing status, job_id link to async job detail
- **Category**: `visual-engineering` | **Skills**: [`frontend`, `visual-qa`]
- **Verify**: Playwright e2e: live sessions list → click session → detail with stats

### Task 12: Fast-tier language configuration
- **WHERE**: `admin/app/(dashboard)/config/live-languages/page.tsx`, `admin/components/config/fast-languages-form.tsx`
- **HOW**:
  - Config page for `live.fast_languages`: editable list of language codes (en, zh, ko, hi, fr) with model endpoint per language
  - Add/remove languages. Each entry: language code (ISO 639-1), model service address, status (active/inactive)
  - Write to service_config table under key `live.fast_languages`
  - Show GPU allocation per language model
- **Category**: `visual-engineering` | **Skills**: [`frontend`]
- **Verify**: Playwright: add language → save → refresh → language persists

### Task 13: Live config settings management
- **WHERE**: Extend `admin/app/(dashboard)/config/page.tsx` (add live section), `admin/components/config/live-config-form.tsx`
- **HOW**: New config fields:
  - `live.turn_silence_threshold_ms` (integer, 100-5000ms, default 800)
  - `live.unclaimed_session_ttl_seconds` (integer, 3600-86400, default 7200)
  - `live.fallback_model_address` (string, URL)
  - `live.correction_enabled_by_default` (boolean)
  - `live.default_access_token_lifetime_seconds` (integer, default 7200)
  - `live.default_refresh_token_lifetime_seconds` (integer, default 86400)
  - Validation per PRD live §6: unclaimed_session_ttl must be 3600-86400
- **Category**: `visual-engineering` | **Skills**: [`frontend`, `security-review`]
- **Verify**: Playwright: edit each setting → save → verify persisted

### Updated Acceptance Criteria
- [ ] Live sessions page shows active/closed/expired sessions with real-time updates
- [ ] Fast-tier language config editable via dashboard
- [ ] Live config settings (TTL, thresholds, model addresses) editable via dashboard
- [ ] All new tRPC routers tested via `bun test`

### Updated Commit Strategy (additions)
11. `feat(admin): add live sessions monitoring page with tRPC router`
12. `feat(admin): add fast-tier language configuration management`
13. `feat(admin): add live system config settings page`
