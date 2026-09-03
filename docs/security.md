# Security Review

Phase 11 security review pass (Task 7). Findings are split into **fixed** (HIGH/CRITICAL)
and **documented** (LOW/MEDIUM, with justification where not fixed).

## Fixed (HIGH)

| ID | Finding | Fix |
|---|---|---|
| F3 | Webhook URL stored without validation (`gateway/src/routes.rs`) | Reject non-`http(s)` schemes, `localhost`, loopback/private/link-local/unspecified IPs before enqueueing. New `sap_core::security::validate_webhook_url`. |
| F4 | Webhook delivery followed redirects → SSRF + transcript egress (`finalize-worker/src/webhook.rs`) | Disable redirects (`redirect::Policy::none`) + re-validate URL. |
| F12 | Admin fell back to known secret `dev-secret` / `postgres:password` when env missing (`admin-packages/env/src/server.ts`) | `BETTER_AUTH_SECRET` (min 16) and `DATABASE_URL` now required, no insecure defaults. |
| F13 | Hardcoded `BETTER_AUTH_SECRET: dev-secret-change-in-prod` in Swarm manifest (`docker/docker-stack.yml`) | Replaced with Docker secret (`better_auth_secret`, mounted at `/run/secrets/better_auth_secret`). |
| F15 | Hardcoded HMAC fallback key in token signing (`sap-auth/src/token.rs`) | Fail-closed: missing/empty `SAP_AUTH_SECRET` returns an error (fixed key only under `#[cfg(test)]`). |
| F14 | Real `BETTER_AUTH_SECRET` committed to git history (`admin/.env`, commit `461b403`) | File is gitignored and untracked; **the secret must be rotated** — it remains recoverable from history. |

The `admin` service now reads `BETTER_AUTH_SECRET` (or `BETTER_AUTH_SECRET_FILE` for Docker
secrets). Swarm deploy requires: `docker secret create better_auth_secret <file>`.

## Documented (LOW/MEDIUM)

Not fixed; each is low-risk for the current deployment model (internal/VPC gateway, dev
credentials, single-tenant) and/or requires an infra change out of scope for this phase.

| ID | Severity | Finding | Justification |
|---|---|---|---|
| F1 | MEDIUM | External-Postgres tier accepts client-supplied `postgres_url`/table/columns (allowlist blocks SQLi, but arbitrary host connect is possible) | IDs sanitized + values bound; host restriction requires deploy-time config. Accept for internal callers. |
| F2 | MEDIUM | External-API tier fetches from client-supplied `api_base_url` (SSRF) | Redirects now disabled (fix applied); base-URL allowlist is a deploy-time policy decision. |
| F5 | MEDIUM | No explicit upload size limit (implicit axum 2 MiB cap) | Needs a product decision on max audio size; document + add `DefaultBodyLimit` in a later phase. |
| F6 | MEDIUM | No MIME/magic-byte validation on upload | WAV is validated during preprocess decode; add content sniffing later. |
| F7 | LOW | `request.audio_path` required but overwritten | Cosmetic; documented in API reference. |
| F8 | LOW | Unknown JSON fields silently accepted | Low risk; `deny_unknown_fields` would break forward-compat. |
| F9 | MEDIUM | No rate limiting / API auth on gateway | Gateway is internal/VPC-only per design; rate-limit at the reverse proxy. |
| F10 | LOW/MEDIUM | Session cookie `Secure` flag not set (base URL `http`) | Local/dev deploys; set `BETTER_AUTH_URL` to `https` behind TLS termination. |
| F11 | MEDIUM | Open registration; any user can read all jobs/transcripts | Admin role is enforced for config mutations; tighten registration in a later phase. |
| F16 | MEDIUM/LOW | `SapConfig` default Postgres URL `sap:sap_dev@localhost` | Dev fallback only; overridden by env in all deploy files. |
| F17 | MEDIUM | Containers run as root (only `asr-live-fallback` has `USER sap`) | Requires per-service uid/gid + volume permission changes; track as hardening. |
| F18 | MEDIUM | Compose hardcodes `sap_dev` + publishes Redis/Postgres to all interfaces | Dev-only compose; stack pins to the overlay network. |
| F19 | MEDIUM | Stack uses plaintext env for `DATABASE_URL` (not Docker secrets) | Accepted for MVP; migrate DB creds to secrets with the auth-secret change. |
| F20 | MEDIUM | Compose `BETTER_AUTH_SECRET` dev default `dev-secret-change-me` | Dev-only; production uses the Docker secret (F13). |

## Verified-safe areas

- External-Postgres identifiers allowlisted (`^[A-Za-z_][A-Za-z0-9_]*$`) and user-id values
  SQL-bound (`ANY($1)`), never interpolated — no SQLi.
- Path traversal: `{shared_volume}/{JobId}` uses server-generated UUIDv4, never client input.
- better-auth: CSRF origin checks, scrypt password hashing, `role` additionalField is
  `input: false` (no self-elevation).
- No `privileged`, `network_mode: host`, or dangerous `cap_add` anywhere.
- `held_connection.rs` does only Redis pub/sub (not webhook delivery) — no SSRF there.
