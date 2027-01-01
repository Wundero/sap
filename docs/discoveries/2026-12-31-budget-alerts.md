# Budget alerts (#124 alerting slice)

- **Migration 0055 adds alert defaults, tenant alert amounts, and alert history.**
  `tenant_spend_default_alerts` is seeded with `$1`, `$100`, and `$1,000`; existing
  tenants inherit that list once, and `initialize_tenant_spend_tx` copies the current
  defaults when a new tenant's spend row is created. Changing defaults leaves existing
  tenants alone unless `apply_to_existing` is set. The migration is standalone and does
  not alter the spend-limit core tables.
- **Active/inactive state is derived from the effective limit.** Alerts at or below the
  effective limit (or all alerts when unlimited) are active. Lowering a limit keeps
  existing amounts in the list as inactive; raising it reactivates them. New amounts
  above the limit are rejected, while existing inactive amounts may remain in a
  replacement list so tenants can keep them without deleting and losing them.
- **Once-per-period firing uses unique history rows under the spend-row lock.**
  `tenant_budget_alert_events` has `UNIQUE (tenant_id, period_start, alert_key)` with
  keys `threshold:<amount>` and `limit_reached`. Evaluation locks and refreshes the
  tenant spend row, computes current spend from attributed non-admin-only cost records
  (overhead/email/idle and unpriced `$0` rows excluded), inserts newly crossed thresholds
  and the distinct limit-reached row in one transaction, and emits one tenant webhook
  event. Period advancement changes `period_start` so alerts re-arm; late cost
  adjustments keep their original `occurred_at` and are picked up on the next evaluation
  without re-firing already-fired keys.
- **Coalesced delivery uses the existing outbox and fixed templates.** All newly crossed
  thresholds in one evaluation share a `batch_id` and produce one `budget_alert` email
  listing the amounts (template summary placeholder) plus a separate mandatory
  `spend_limit_reached` email when the limit is reached. Deterministic outbox idempotency
  keys based on `batch_id` and recipient hash make retries safe; the outbox still owns
  provider retries and permanent failures. Only verified billing contacts receive alerts,
  optional `budget_alert` preferences are respected, and the limit-reached notice ignores
  the optional opt-out. The periodic evaluator runs on its own 60-second loop using the
  existing email runtime; missing email configuration skips email delivery while still
  recording alerts and webhook events.
- **APIs, SDK, events, and privacy.** Public `GET/PUT /v1/budget-alerts` and
  `GET /v1/budget-alerts/history` expose settings, active state, current spend, and
  history for the caller's tenant; admin tenant endpoints expose the same data and
  alert updates under tenant read/write scopes. Responses contain only internal tenant
  IDs, amounts, and timestamps, never addresses or message content, and are listed in
  the admin privacy allowlist. New tenant-scoped webhook events are
  `spend.alerts.updated` and `spend.alert.triggered`; both public and admin OpenAPI
  snapshots and generated SDK clients were regenerated.
- **Limits.** Evaluation is periodic (60 seconds) rather than synchronous with each cost
  write; late corrections are eventually noticed on a later scan. A limit of exactly `$0`
  follows the parent core comparison and is treated as reached at `$0`; normal positive
  limits never trigger from missing prices, overhead, or email costs. No live mail
  transport or AWS billing comparison was attempted in this slice.
