# Email delivery

SAP sends email through one outbox-backed delivery interface with two explicitly
selected backends: Amazon SES v2 or generic SMTP with TLS. Email is **off** until
`email.backend` (or `SAP_EMAIL_BACKEND`) is set to `ses` or `smtp`. There is **no automatic fallback** between backends: if SES fails, SAP retries the SES outbox
message and never silently sends through SMTP.

Messages are written to the Postgres `email_outbox` table in the same transaction
as the event that caused them, then delivered by a worker role. Each backend is
called through the same interface and passes the same contract tests. Recipient
addresses are encrypted at rest with `SAP_EMAIL_ENCRYPTION_KEY` (or `_FILE` /
`_COMMAND`), never logged, and terminal outbox rows are deleted after
`email.retention_days` (default 30 days). Every provider-accepted attempt is
recorded in the usage ledger as admin-only email overhead, priced by the cost
engine; it is never charged to a tenant.

## Configuration

```toml
[email]
backend = "ses"                 # explicit: "ses" or "smtp"; unset/off disables email
from_address = "sap@example.com"
reply_to_address = "support@example.com" # optional
rate_limit_per_second = 1       # per-worker/provider send rate; production SES may raise this
retention_days = 30             # terminal outbox row retention

[email.ses]
region = "us-east-1"
configuration_set = "sap-email"         # SES configuration set for event publishing
notification_topic_arn = "arn:aws:sns:us-east-1:123456789012:sap-email-events"

[email.smtp]
host = "smtp.example.com"
port = 587
tls = "starttls"                # "starttls" or "implicit"; plaintext is not supported
username = "sap"
password_file = "/run/secrets/smtp-password" # or password_env / password_command
# ca_file = "/etc/ssl/certs/private-smtp-ca.pem" # optional private CA
```

Environment variables override file values: `SAP_EMAIL_BACKEND`,
`SAP_EMAIL_FROM`, `SAP_EMAIL_REPLY_TO`, `SAP_EMAIL_RATE_LIMIT_PER_SECOND`,
`SAP_EMAIL_RETENTION_DAYS`, `SAP_EMAIL_ENCRYPTION_KEY` (64 hex characters),
`SAP_SES_REGION`, `SAP_SES_CONFIGURATION_SET`,
`SAP_SES_NOTIFICATION_TOPIC_ARN`, `SAP_SMTP_HOST`, `SAP_SMTP_PORT`,
`SAP_SMTP_TLS`, `SAP_SMTP_USERNAME`, `SAP_SMTP_PASSWORD`,
`SAP_SMTP_PASSWORD_FILE`, `SAP_SMTP_PASSWORD_COMMAND`, and `SAP_SMTP_CA_FILE`.
The SMTP password is always read from a secret source, never from the settings
table or a literal `password` TOML field. File/command sources are re-read for
each send attempt, so rotating the mounted secret takes effect without downtime
or a process restart; environment values require a restart.

If `SAP_EMAIL_BACKEND` is unset or `email.backend` is omitted, email is off.
Features that require email report that email is not configured (the admin stats
endpoint returns `configured: false`, the SES notification endpoint returns 503,
and `sap email test` exits with a clear message) while the rest of SAP continues
to work normally.

## Amazon SES v2

The SES backend uses the AWS SDK for Rust (`aws-sdk-sesv2`) with the standard
AWS credential chain. SAP stores no AWS access keys. The chain covers an **ECS task role**, **EKS workload identity** (Pod Identity or IRSA), an **EC2 instance role**, environment credentials, or a local AWS profile; the SDK loads and
renews temporary credentials automatically. Only the worker role that runs the
outbox worker needs SES send permission, so the API servers do not need it.

New AWS accounts start in the SES sandbox, which only delivers to verified
addresses. Verify the sending identity (and any sandbox recipients, or request
production access) before relying on delivery. Set `email.ses.configuration_set`
so SES event publishing can publish bounces and complaints to SNS, and set
`email.ses.notification_topic_arn` to the SNS topic allowed to call SAP's
notification receiver.

### Minimal send policy

Attach this policy to the worker role (replace the account, region, identity,
configuration set, and sender address). It grants only `ses:SendEmail` on the
sending identity and configuration set, limited to the configured sender with
the `ses:FromAddress` condition. No read, configuration, or raw-send actions
are needed.

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": ["ses:SendEmail"],
      "Resource": [
        "arn:aws:ses:us-east-1:123456789012:identity/example.com",
        "arn:aws:ses:us-east-1:123456789012:configuration-set/sap-email"
      ],
      "Condition": {
        "StringEquals": {
          "ses:FromAddress": "sap@example.com"
        }
      }
    }
  ]
}
```

A missing or incorrectly scoped permission returns a permanent, clear error from
SES delivery naming `ses:SendEmail`, `ses:FromAddress`, and this document, rather
than retrying forever or falling back to SMTP. `ses:SendEmail` is the SES v2
operation used by the simple-content backend.

### Bounce and complaint notifications

Each successful send stores the SES `MessageId` on the outbox row. Configure the
SES configuration set event destination to publish `Bounce` and `Complaint`
events to the SNS topic in `notification_topic_arn`, and point the SNS HTTPS
subscription at:

```
POST /v1/email/ses/notifications
```

The receiver checks the SNS envelope signature (SHA1 or SHA256 PKCS#1 v1.5)
against the certificate fetched only from an HTTPS `sns.<region>.amazonaws.com`
URL, requires the configured topic ARN, and confirms subscriptions only after a
valid signature. Bounced and complaining addresses are stored only as keyed
hashes in `email_suppressions`; pending outbox messages to those addresses are
blocked and future enqueues fail with a conflict until an admin clears the
suppression. Matching a stored provider message ID marks the outbox row with the
provider event for statistics.

## SMTP with TLS

The SMTP backend requires STARTTLS or implicit TLS; plaintext `tls = "none"` is
rejected at configuration load. It supports username/password authentication
with credentials read from the configured secret source. For a signed SMTP
certificate, use the system trust store or set `email.smtp.ca_file`. Transport
4xx replies and network/TLS timeout errors retry; permanent 5xx replies stop, and
authentication failures produce a clear permanent error without exposing the
secret. SMTP headers are validated so recipients and subjects cannot inject CR/LF.

## Outbox, retries, priorities, and rates

The worker claims rows with `FOR UPDATE SKIP LOCKED`, records a five-minute
lease in `next_attempt_at`, and acknowledges success immediately after the
provider accepts the message. A crash before acknowledgment leaves the row
pending, so it is retried after the lease and messages are not lost; at-least-
once delivery means a crash in the tiny window after provider acceptance can
occasionally duplicate one message. Temporary errors retry with increasing
exponential delays (30s, 60s, ..., capped at 6 hours) up to 12 attempts or 72
hours, then become terminal failures. Permanent errors stop immediately.
Messages are ordered by priority (verification before security, transactional,
and alerts), and `rate_limit_per_second` is enforced across workers before
claiming each attempt.

## Admin visibility and commands

Admin endpoints use existing admin credential scopes and never return addresses
or message content:

- `GET /v1/admin/email/stats` (`read_only` or `billing`): counts, failures,
  bounces/complaints, attempts, and admin-only cost grouped by message type and
  tenant ID. Cost comes from the cost engine's `category = 'email'` records.
- `GET /v1/admin/email/suppressions` (`read_only` or `billing`): suppression
  hashes, reasons, provider message IDs, and timestamps; no addresses.
- `DELETE /v1/admin/email/suppressions/{address_hash}` (`settings`): clears a
  suppression and writes an admin audit record.

Send a test message through the configured backend and outbox:

```bash
SAP_EMAIL_BACKEND=smtp SAP_SMTP_HOST=smtp.mailpit SAP_SMTP_PORT=1025 \
  SAP_EMAIL_FROM=sap@localhost.test SAP_SMTP_CA_FILE=/etc/sap/email-ca.pem \
  DATABASE_URL=postgres://sap:sap@postgres:5432/sap \
  sap email test --to dev@example.com
```

## Local development with Compose

`docker/platform-compose.yml` includes the local `mailpit` mail catcher under
the opt-in `email` profile, using STARTTLS with a local development certificate.
Development never sends real mail: email stays off unless you explicitly start
the profile and enable SMTP to the local catcher with the example file:

```bash
docker compose -f docker/platform-compose.yml \
  --env-file docker/env/email.env \
  --profile email up -d --build postgres mailpit sap-server
```

The catcher UI is on `http://127.0.0.1:8025`. The example key and certificate in
`docker/env/email.env` and `docker/email/` are for local development only. To run
the outbox worker locally, also set `SAP_ROLES=api,worker` and
`SAP_WORKER_KEY` for `sap-server`, or use `sap email test` which queues and
delivers one message synchronously. Kubernetes deploys remain opt-in: set the
worker role's IAM/IRSA/Pod Identity permission and add the `[email]` TOML to
`sapConfig` or provide the `SAP_EMAIL_*` environment variables explicitly.

## Message catalogue, branding, and previews

SAP sends only fixed, translated catalogue messages in plain text and HTML. The English
catalogue covers `verify_email`, `tenant_invite`, `signup_approved`, `signup_rejected`,
`team_invite`, `budget_alert`, `spend_limit_reached`, `tenant_suspended`,
`tenant_deleting`, `credential_created`, `credential_expiring`, `admin_signup_waiting`,
and `admin_email_failing`. Messages never contain transcripts, recording titles, speaker
names, user references, or credential values. Template values are limited to deployment
branding, configured links, expiry text, and the numeric budget threshold.

Branding and links are configured per deployment; links are always built from these
addresses and never from the incoming request `Host` header:

```toml
[email]
brand_name = "Example SAP"
brand_logo_url = "https://static.example.com/logo.svg" # optional
brand_primary_color = "#0f766e"
brand_background_color = "#f8fafc"
brand_text_color = "#111827"
panel_url = "https://panel.example.com"               # required for link-bearing messages
admin_url = "https://admin.example.com"               # falls back to panel_url
support_url = "https://support.example.com"           # optional footer link
verification_ttl_seconds = 86400
verification_resend_seconds = 300
verification_resend_limit = 3
address_hourly_limit = 5
tenant_hourly_limit = 100
admin_addresses = ["ops@example.com"]
locale = "en"
```

Corresponding environment variables are `SAP_EMAIL_BRAND_NAME`,
`SAP_EMAIL_BRAND_LOGO_URL`, `SAP_EMAIL_BRAND_PRIMARY_COLOR`,
`SAP_EMAIL_BRAND_BACKGROUND_COLOR`, `SAP_EMAIL_BRAND_TEXT_COLOR`, `SAP_EMAIL_PANEL_URL`,
`SAP_EMAIL_ADMIN_URL`, `SAP_EMAIL_SUPPORT_URL`, `SAP_EMAIL_VERIFICATION_TTL_SECONDS`,
`SAP_EMAIL_VERIFICATION_RESEND_SECONDS`, `SAP_EMAIL_VERIFICATION_RESEND_LIMIT`,
`SAP_EMAIL_ADDRESS_HOURLY_LIMIT`, `SAP_EMAIL_TENANT_HOURLY_LIMIT`,
`SAP_EMAIL_ADMIN_ADDRESSES` (comma-separated), and `SAP_EMAIL_LOCALE`. Colours must be
`#RRGGBB`; URLs must be absolute http(s) without credentials, query, or fragment.

Preview messages without a database or mail backend:

```bash
sap email preview --type verify_email --format text
sap email preview --type budget_alert --format html
sap email preview --format json
```

`--brand-name`, `--logo-url`, `--primary-color`, `--background-color`, `--text-color`,
`--panel-url`, `--admin-url`, and `--support-url` override defaults for previews.

## Contacts and verification

Each tenant manages verified `billing`, `security`, and `general` contacts through the
public tenant API using a `tenant_admin` credential with the `contacts:manage` scope.
SAP still has no user accounts. Routes:

- `GET /v1/contacts` lists contacts; `POST /v1/contacts` adds an unverified contact and
  queues its verification message; `DELETE /v1/contacts/{contact_id}` removes it.
- `POST /v1/contacts/{contact_id}/verify` resends verification within the per-address
  hourly limit and the configured resend interval/hourly cap.
- `GET` and `PUT /v1/contacts/{contact_id}/preferences` read or change optional
  `budget_alert`, `credential_created`, and `credential_expiring` preferences.

Verification tokens are generated with 256 bits of randomness, stored only as SHA-256
hashes with an expiry and consumed timestamp, and are single-use. Confirmation is
`POST /v1/email/verifications/confirm` with the opaque token from the configured panel
link. Unverified contacts receive nothing except verification; other messages to their
address are skipped until verification succeeds.

Optional messages include an unsubscribe link built from the configured panel address.
`POST /v1/email/unsubscribe` accepts the opaque link token, disables that message type for
the address, and is idempotent. Optional admin alerts use the same preference store.

## Restricted panel endpoint

Panels send fixed messages through `POST /v1/email/messages` using a tenant credential
with the `messages:send` scope. App keys, delegated grants, and OAuth client tokens are
rejected. The request accepts only `message_type`, `recipient`, and an optional opaque
`token`; any other field (including free text, subjects, or content) is rejected.
Allowlisted panel message types are `verify_email`, `tenant_invite`, `signup_approved`,
`signup_rejected`, and `team_invite`.

The endpoint consumes per-tenant and per-address hourly limits and returns the same
`202 {"accepted": true}` response whether an address is unknown, known, unverified,
verified, or suppressed, so callers cannot probe addresses. Verification tokens supplied
by panels are stored only as hashes too. `sap` implements enqueue seams for sign-up,
budget/spend, suspension/deletion, credential, and admin alerts. Tenant sign-up uses the
`verify_email`, `tenant_invite`, `signup_approved`, `signup_rejected`, and
`admin_signup_waiting` messages as described in [signup.md](signup.md); budget alert
rules, panel UIs, and admin email pages remain in later slices.

## Retention and privacy

Outbox rows contain encrypted addresses and message content and are pruned
after `email.retention_days` (default 30 days) by the periodic cleanup loop;
keep retention above the 72-hour retry window so pending retries are not lost. Addresses are encrypted
with AES-256-GCM under `SAP_EMAIL_ENCRYPTION_KEY`; suppression matching uses a
keyed HMAC-SHA-256 hash. Recipient addresses are redacted from errors, structured
logs, and admin responses. Email delivery cost is always recorded under the
shared overhead tenant as non-billable with `overhead_cause = 'email'` and
`admin_only = true`, so it never appears in tenant usage or tenant pricing.
