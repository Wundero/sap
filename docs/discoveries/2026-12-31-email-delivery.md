# Email delivery (#125)

- **One outbox and one backend interface, selected explicitly.** Migration `0052`
  adds `email_outbox` and `email_suppressions`. `email.backend`/`SAP_EMAIL_BACKEND`
  chooses `ses` or `smtp`; unset/off leaves email disabled with clear "not configured"
  responses. There is no fallback path. Messages are enqueued with
  `Store::enqueue_email_tx` in the causing transaction, encrypted with AES-256-GCM
  under `SAP_EMAIL_ENCRYPTION_KEY`, keyed-hashed with HMAC-SHA-256 for suppressions,
  and pruned after retention. `NewEmailMessage`/`ClaimedEmail`/`OutboundEmail` redact
  recipient and content from `Debug`; provider errors redact address-like tokens.
- **SES uses `aws-sdk-sesv2` and the standard credential chain.** `aws-config` with
  `rt-tokio`, `rustls`, `default-https-client`, and `credentials-process` supplies
  ECS task roles, EKS workload identity/IRSA, EC2 instance roles, profiles, and
  environment credentials, refreshing temporary credentials automatically. SDK retries
  are disabled so the outbox owns backoff and accepted-attempt accounting. Missing
  `ses:SendEmail` returns a permanent error naming `ses:SendEmail`, `ses:FromAddress`,
  and `docs/email.md`. The configuration set is sent on every request; region comes
  from `email.ses.region`/`SAP_SES_REGION`/`AWS_REGION`.
- **SMTP requires TLS and re-reads its secret per send.** Lettre runs STARTTLS or
  implicit TLS only (plaintext is rejected at config load). File and command password
  sources are resolved on every send attempt so mounted-secret rotation works without a
  restart or downtime. SMTP 4xx/transport failures retry while 5xx/auth failures stop.
- **Retries, rate limits, priorities, and duplicates.** Claims use
  `FOR UPDATE SKIP LOCKED`, a five-minute lease in `next_attempt_at`, and an advisory
  lock + one-second attempt count for the provider rate limit. Priority ordering puts
  verification before security, transactional, and alerts. Temporary failures use
  exponential backoff from 30s up to 6h, bounded by 12 attempts/72h; permanent errors
  stop immediately. A crash before `complete_email_send` retries after the lease;
  at-least-once delivery can rarely duplicate a message accepted just before a crash.
- **Bounce/complaint verification and cost.** SNS notifications are verified (SHA1 or
  SHA256 PKCS#1 v1.5, HTTPS `sns.*.amazonaws.com` certificate URL, exact topic ARN)
  before recipients are trusted and subscriptions confirmed. Matched provider message
  IDs mark the outbox event; hashed suppressions block enqueue/claims until an admin
  clears the hash. Each accepted attempt (including retries that reached the provider)
  appends an idempotent `email`/`items` ledger row under the reserved shared overhead
  tenant with `overhead_cause = 'email'`, `resource_id = original tenant`,
  `stage = message_type`, and provider in `destination`. Cost generation
  prices these with the existing #109 `costs.email.usd_per_message` engine as
  admin-only overhead; tenant price is always zero.
- **Admin and local tooling.** `GET /v1/admin/email/stats` (read_only/billing),
  `GET /v1/admin/email/suppressions` (read_only/billing), and
  `DELETE /v1/admin/email/suppressions/{hash}` (settings, audited) never return
  addresses or content. `sap email test --to ADDRESS` queues and sends one message.
  Compose adds an opt-in `email` profile with a STARTTLS Mailpit catcher, TLS
  certificates/CA under `docker/email/`, and `docker/env/email.env`; Helm adds optional
  email/SMTP secret keys and remains off unless configured.
- **Limits.** SES/SNS behavior was tested against wiremock/local SNS fixtures and a
  local STARTTLS SMTP server, not live AWS (no live AWS credentials/billing check was
  run). Attachment data bytes are stored on outbox rows but the existing #109 price
  book only defines the per-message email price, so attachment data pricing is not
  implemented in this slice. The admin OpenAPI snapshot and generated admin client
  (`openapi/admin.json`, `src/api-types.ts`, `src/generated.ts`) were regenerated after
  rebasing onto the reporting stack; the public SDK is unchanged because the SNS
  receiver is intentionally not in the public OpenAPI document. Message templates,
  contacts, verification links and the restricted panel endpoint remain #126.
