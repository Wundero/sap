## 0.1.1 (2027-01-01)

### Features

- Add caller-language speech segments with pause-preferred chunk cuts.
- Derive review confidence and flags from model capabilities.
- Add word-level timing contracts to processing, the API, and SDK schemas.
- Add scheduling roles and per-role limits, priority queues, and KEDA scaling signals for live, correction, and recording work.
- Add DNS stable-name discovery, gateway session forwarding, and cluster metrics.
- Add model replica policies, zone-aware placement, and free-slot routing.
- Add remote model step execution over authenticated iroh streams.
- Add validated expected-language policy handling, transcript evidence and review flags, and regenerated API SDKs.
- Bias Parakeet transcription with validated keyterm limits, sounds-like hints, and ignored-keyterm warnings.
- Add a second speech check over audio uncovered by the initial loudness windows.
- Detect and filter invented streaming transcript text and report audit removal counts.
- Add caller-declared local/remote track relationships and conservative post-transcription echo detection that hides marked utterances by default while exposing them with `include_echo=true`.
- Add scoped admin credentials, admin audit actor reporting, the admin resource API, privacy allowlist checks, and the separate typed admin client.
- Add admin operations reads for jobs, queues, workers, models, versions, evaluation and shadow results and cluster state, plus gated model promotion/rollback endpoints with audit and privacy allowlist coverage.
- Ship the optional admin control panel and shared UI package for the multi-tenant platform.
- Add admin panel tenant, settings, model, email, defaults and access pages.
- Add admin panel reporting and audit pages.
- Add admin usage, cost, machine, overhead and performance reporting endpoints with filters, grouping, time steps, stable cursors, CSV export, replica-combined percentiles, privacy allowlist coverage and generated admin SDK methods.
- Measure GPU, CPU and memory use per model request, add machine heartbeats and reconciliation, and complete machine/model telemetry metrics.
- Add the exact-decimal usage cost engine, price sources and overrides, markup history, audits and operation cost estimators.
- Add outbox-backed SES v2 and TLS SMTP email delivery with retries, priorities, bounce/complaint verification, encrypted addresses, admin stats, and admin-only email cost recording.
- Add fixed branded text/HTML email templates and previews, verified tenant contacts and preferences, hashed single-use verification links, unsubscribe links, and a restricted allowlisted panel messaging endpoint with per-tenant and per-address limits.
- Add app-scoped privacy export/deletion and configurable retention policies.
- Add per-tenant spend limits with admin and tenant bounds, configurable UTC reset periods, expected-cost reservations, spend errors, live-session warnings, audit/webhook events, and admin/public APIs and SDK support.
- Meter audio storage byte-hours, object requests, temporary disk and network traffic by destination class, with external lifecycle correction.
- Add always-on telemetry instrumentation, durable performance summaries, optional OTLP/Prometheus export, and protected metrics endpoints.
- Ship the separate reference tenant control panel with sign-up, team access and encrypted tenant credentials.
- Add tenant usage and cost reporting endpoints with grouping, time steps, filters, finality and adjustments, CSV/cursors, markup-inclusive tenant prices, usage-only deployment mode, and typed server SDK methods.
- Add tenant lifecycle states, tenant-level credentials and rotation, default tenant limits, and single-tenant setup.
- Add the durable append-only usage ledger with app-user attribution, overhead causes, rebuildable hourly/daily rollups, separate retention, and ledger-integrated quota and operation instrumentation.
- Batch and parallelize GPU speech segments across recordings with bounded memory, fair scheduling, per-segment persistence, OOM adaptation, and tenant-isolated results.
- Deploy one shared Rust GPU speech worker in Helm and Compose and remove the Python Qwen ASR service.
- Wire `transcribe_cpp` manifests, GPU memory preflight, precision audit, and GPU child health/metrics.
- Add a crash-isolated Rust GPU worker child supervisor and `transcribe-cpp` adapter.
- Add `sap gpu-bench` to measure recording speed and cost on a GPU, and ship a pinned Qwen3-ASR 1.7B manifest for the GPU worker. Fix the GPU build of `sap`, which did not compile.
- Add speaker label overrides, ordered speaker candidate names, in-transcript name replacement, and per-channel speaker settings.
- Restore consensus transcript agreement scores, review flags, contested spans, and configurable QA thresholds.
- Add browser recording capabilities with bearer HTTP upload/download, first-message single-use WebSocket authentication, hashed rotating reconnect tokens, and scoped revocation/suspension/session-closure handling.

#### Add AWS IAM role OAuth clients verified through STS, admin mapping/audit,

server SDK SigV4 credential helper, and documentation.

#### Add dynamic OAuth client registration with tenant registration tokens, RFC 7591

registration and RFC 7592 read/update/delete, opt-in client ID metadata documents,
scope and client-type bounds, per-app and per-minute limits, unused-client expiry,
SSRF-safe metadata fetching, audit records, and typed server SDK management methods.
Browser redirect, authorization-code, and refresh-token flows are refused with
standard OAuth errors.

#### Support ARM64/Graviton CPU images with architecture-aware checksummed sherpa-onnx downloads,

publish multi-arch CPU images under one tag, log detected CPU model/features at startup,
and place CPU workloads on ARM and GPU workloads on x86 in deployment examples.

#### Add per-tenant budget alert defaults, active/inactive thresholds, once-per-period

coalesced email and webhook alerts, limit-reached notices, alert history, public and
admin APIs, OpenAPI/SDK clients, and webhook events.

#### Add versioned validated runtime settings with previews, restores, TOML export, locking, conflict

detection, node propagation reporting and alerts, per-tenant overrides, and evaluation gate
evidence enforced for model promotion.

#### Add tenant sign-up with invite, approval, open, and closed deployment modes,

single-use invites with presets, verified-email activation and show-once
credential recovery, open-mode limits and rate caps, admin approval/rejection,
notifications, audit, OpenAPI, and SDK support.

#### Add the OAuth client-credentials authorization server with secret,

`private_key_jwt`, and trusted workload OIDC clients, admin management and
rotation, DB-checked revocations, SSRF-safe JWKS fetching, and server SDK token
acquisition helpers.

#### Add the tenant management public API for apps, API keys, OAuth clients,

bounded limits and usage, granted storage/speaker visibility, confirmation-gated
app deletion, tenant audit history, and typed server SDK methods.

### Fixes

- Add the in-process Apache-2.0 tinyasr ASR backend with opt-in checksum-verified packs, language/script selection, streaming, and release panic containment.
- Fix mesh placement, drain, readiness, and ownership routing bugs.
- Cache decoded 16 kHz live audio with bounded storage and quota enforcement for rolling correction.
- Add a catalog-driven direct model asset resolver for pinned public hosts (with gzip verification, custom mirrors/fallback, Cache Storage/offline reuse, opt-in persistence, 429 retry, clear errors, and licence/attribution metadata), generate the SDK catalog from the JSON configs with drift tests, and pin tinyasr model downloads to Hugging Face commit 0b8ad96 including tinylid.
- Include third-party license notices in the container images.
- Add the tenant panel API demo pages and include all tenant/app scopes on the first tenant credential issued after sign-up verification.
- Skip silent audio windows and accept all-empty consensus hypotheses during transcription.

#### Allow cross-origin browser requests, including credentialed cookie-based clients,

with permissive CORS on the API router.
