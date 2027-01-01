# Admin panel reporting pages (#120 first slice)

- **Reporting pages are server-rendered and only call the admin API.** Each
  route resolves the panel session with the existing sign-in/denial redirects,
  then calls `createPanelAdminClient(session)` (role-scoped credential plus
  `x-sap-actor`) on the server. No page imports the panel database or `@sam-audio/store`.
- **CSV needs a separate server transport.** The generated admin client parses
  every JSON-content operation as JSON, so `format=csv` fails its response
  handling. `/api/admin/export/[kind]` uses the same role credential and actor
  headers through `adminAuthHeaders`/`fetchReportCsv` and the generated
  operation path, after rebuilding an allowlisted CSV query from the panel URL.
- **Overview active sessions are active work leases.** The admin reporting API
  exposes `capacity.active_leases` and active workers rather than a separate live
  session count; the overview card labels this as active sessions/work leases
  (sessions and jobs) and shows active workers beside it.
- **Overhead trend uses the cost report.** `/v1/admin/costs/overhead` returns
  cause/tenant rows without a time series, so the trend section queries
  `/v1/admin/costs` grouped by `cause` and `billing_class` with hour/day/month
  steps and keeps only `overhead`/`idle` rows. The causes/tenant table still uses
  `/v1/admin/costs/overhead` for exact totals.
- **Machines joins two admin reads.** Hardware and loaded models come from
  `/v1/admin/cluster`; use, idle time/cost, utilization, unpriced records and
  missing prices come from `/v1/admin/costs/machines`. The two sections stay
  independent so a disabled cluster view still shows machine costs.
- **Privacy is enforced twice for audit pages.** The API sanitizes audit
  before/after and model parameters; the panel drops free-text/name/user-
  reference/transcript/audio keys again and only renders non-content model
  parameters. Reports never render `user_reference`, app/tenant names or
  content fields even if an upstream response includes extra fields.
- **Browser tests use a fake SAP admin API.** Playwright starts
  `tests/browser/fake-sap.ts` on `127.0.0.1:18080`, which validates the
  role-specific bearer credential and exact reported actor per persona and can
  return forbidden sentinel fields to prove the UI does not render them. The
  browser suite re-seeds the panel database before reporting tests because the
  existing removal test deletes the owner member.
- **All four panel roles can read and export reporting.** The server's
  `BillingRead`/`AuditRead` checks allow `read_only`, `billing` and `full`, and
  every panel role includes one of those scopes, so navigation/capability guards
  show the reporting sections to all four roles while the API remains the
  authority (403 shows the report error state). There are no dangerous actions
  in this reporting slice; later operations pages will gate writes separately.
