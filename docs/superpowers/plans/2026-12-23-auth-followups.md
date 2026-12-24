# Authentication and Quota Follow-up Plan

> **For agentic workers:** Treat each section as a separate future plan. None is required for the correctness of the three core plans.

**Spec:** `docs/superpowers/specs/2026-12-23-auth-and-quotas-design.md`

## JS server SDK

Build a Node-compatible package for app backends that wraps API-key requests, resource creation with a delegate grant, re-mint, revocation, destination setup reads, and webhook signature verification. Keep credentials server-side and expose helpers that return only the resource and short-lived grant to the browser. Webhook verification and delivery retries need their own design before implementation; do not add an event system merely for this SDK. The package should depend on the stable HTTP contracts, not share Rust internals.

Acceptance: an example backend authenticates its own user, creates a recording and grants access in one call, and returns the grant without placing the API key in browser code.

## Postgres row-level security

Add a second isolation barrier after repository ownership filters are complete. Each transaction sets the tenant/app context from the verified caller. Policies apply to API queries and worker transactions using ownership loaded from claimed work. Admin access uses a separate explicit role and connection. Test pooled connection reuse, worker claims, cascades, and migration behavior. Do not use RLS to replace application authorization or grant checks.

## Rate-limit front cache

Add an optional process-local token bucket that can reject obvious excess cheaply. It never grants a request the database would refuse and does not cache authentication or quota decisions. Measure Postgres contention first; implement only if measurements show the database check is a bottleneck.

## Shared circuit-breaker state and circuit breakers

Circuit breakers are availability behaviour and get a separate design and implementation plan. Define logical service keys, failure and latency windows, closed/open/half-open transitions, retryable errors, fallback behaviour, and metrics. Use process-local state first; share state through Postgres only if multiple hosts produce materially wrong behaviour. Rejected calls do not reserve or charge quota.

## Operational hardening

Document credential rotation overlap, OIDC key-refresh alarms, failed-authentication alerts, destination allow-list review, audit retention, and emergency revocation. Add deployment checks that refuse authenticated-disabled mode outside loopback and verify internal model services require their configured service credential. These are runbooks and startup assertions, not new credential types.
