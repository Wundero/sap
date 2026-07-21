# Phase 16: Authentication System

**Goal**: Implement HMAC-based access/refresh token system. Access token passed as query param for WebSocket handshake (browser limitation), refresh via in-band WebSocket message. POST /v1/auth/refresh endpoint. Fallback ingest uses Bearer token. Every client-facing endpoint authenticated.

**Dependencies**: Phase 01 (sap-auth crate scaffolded), Phase 12 (live-gateway using tokens), Phase 13 (fallback-ingest using tokens).

**Estimated time**: 4-5 hours

---

## Architecture Flow (this phase)

```
Session creation (POST /v1/live-sessions):
    → live-gateway creates session, stores in Redis
    → calls sap-auth::mint_tokens(session_id, config)
    → returns { session_id, access_token, refresh_token, access_token_expires_at }
    → refresh_token stored in Redis: refresh_token:{token} → { session_id, exp }

Client holds:
    access_token  (short-lived, 2h default)
    refresh_token (long-lived, 24h default)

┌─── HTTP endpoints (Bearer token) ───┐
│                                     │
│  POST /v1/live-sessions/{id}/       │
│       submit-for-processing         │──→ AuthLayer extracts Bearer token
│                                     │       ↓
│  POST /v1/fallback-ingest/          │    AuthExtractor validates HMAC
│       {id}/chunks                   │       ↓
│                                     │    AuthenticatedSession { session_id }
│  POST /v1/auth/refresh              │    (refresh endpoint: no Bearer required;
│       (refresh_token in JSON body)  │     refresh_token IS the auth)
│                                     │
└─────────────────────────────────────┘

┌─── WebSocket (query param + in-band refresh) ───┐
│                                                  │
│  WS /v1/live-sessions/{id}/ws                    │
│       ?access_token=sap_at_v1.<payload>.<sig>    │
│                                                  │
│  Before upgrade:                                 │
│    → validate_ws_token(access_token)             │
│    → OK: 101 upgrade                             │
│    → Fail: 401, refuse upgrade                   │
│                                                  │
│  In-band refresh (during connection):            │
│    → client sends:                               │
│      { "type": "auth_refresh",                   │
│        "access_token": "sap_at_v1...." }         │
│    → server validates new token                  │
│    → valid: update session's trusted token       │
│    → invalid: log warning, keep old token active │
│      (NEVER disconnect for bad refresh)          │
│                                                  │
└──────────────────────────────────────────────────┘

Token lifecycle:
    mint → use (access) → expire → refresh → use (new access) → ...
                                            ↓
                                     (refresh token also expires after 24h)
                                            ↓
                                     client must re-create session

    session expiry / deletion:
        → revoke_session_tokens(session_id)
        → delete refresh_token from Redis
        → access tokens become useless after their own short expiry
```

---

## Task Dependency Graph

```
T1 (sap-auth token minting/validation — core crate)
 │
 ├──> T2 (Axum middleware for Bearer token extraction)
 │       │
 │       ├──> T4 (POST /v1/auth/refresh endpoint — depends on T1+T2)
 │       │
 │       └──> T5 (fallback-ingest Bearer token auth — depends on T1+T2)
 │
 └──> T3 (WebSocket auth: query param + in-band refresh)
         │
         └──> T6 (E2E auth integration tests — depends on T1-T5 all complete)
```

T1 is the foundation. T2 and T3 both depend on T1 and are parallelizable. T4 depends on T1+T2 (needs token validation + middleware). T5 depends on T1+T2 (needs Bearer extraction). T6 depends on all tasks completing.

---

## Detailed Tasks

### Task 1: Token minting and validation (sap-auth crate)

- **WHERE**: `crates/sap-auth/src/token.rs`, `crates/sap-auth/src/lib.rs`
- **HOW** (TDD — write token lifecycle tests first):
  - **Step 1a**: Add `sap-auth` to workspace `Cargo.toml` members. Add dependencies: `hmac`, `sha2`, `base64`, `serde`, `serde_json`, `redis` (sap-redis wrapper), `sap-core` (for `SessionId`), `thiserror`, `chrono` (UTC timestamps).
  - **Step 1b**: Define `AuthConfig`:
    ```rust
    pub struct AuthConfig {
        /// HMAC-SHA256 signing key. Loaded from env SAP_AUTH_SECRET or mounted secret file.
        pub signing_key: Vec<u8>,
        /// Access token lifetime in seconds (default: 7200 = 2 hours).
        pub access_token_ttl: u64,
        /// Refresh token lifetime in seconds (default: 86400 = 24 hours).
        pub refresh_token_ttl: u64,
    }
    ```
  - **Step 1c**: Implement `AuthConfig::from_env()`:
    - Read `SAP_AUTH_SECRET` env var. If set, use as signing key directly.
    - If not set, check `SAP_AUTH_SECRET_FILE` for a mounted secret path. Read file contents.
    - If neither is set, panic at startup (no default key — security invariant).
    - Minimum key length: 32 bytes. Reject shorter keys.
  - **Step 1d**: Define token types:
    ```rust
    /// Access token wrapper. Format: sap_at_v1.<base64_urlsafe_json_payload>.<base64_urlsafe_hmac_signature>
    pub struct AccessToken(String);

    /// Refresh token wrapper. Format: sap_rt_v1.<32_byte_hex_random>
    pub struct RefreshToken(String);
    ```
  - **Step 1e**: Implement `mint_tokens`:
    ```rust
    pub fn mint_tokens(
        session_id: SessionId,
        config: &AuthConfig,
    ) -> Result<(AccessToken, RefreshToken), SapError>
    ```
    - Access token payload: `{ "session_id": "...", "exp": <unix_ts>, "iat": <unix_ts> }`.
    - Serialize to JSON → base64url (no padding) → `sap_at_v1.<payload_b64>`.
    - Compute HMAC-SHA256 of the token prefix (everything before the final `.`) using `signing_key`.
    - Append `.` + base64url of HMAC digest.
    - Refresh token: generate 32 random bytes via `getrandom` → hex encode → `sap_rt_v1.<hex>`.
    - Store refresh token in Redis: `SET refresh_token:{hex} {session_id}` with `EX` = `refresh_token_ttl`.
  - **Step 1f**: Implement `validate_access_token`:
    ```rust
    pub fn validate_access_token(token: &str) -> Result<SessionId, SapError>
    ```
    - Strip `sap_at_v1.` prefix. Reject if absent.
    - Split on last `.` → payload_b64, sig_b64.
    - Decode payload_b64 from base64url → JSON → `TokenPayload { session_id, exp, iat }`.
    - Recompute HMAC of `sap_at_v1.<payload_b64>` → compare with decoded signature (constant-time: `hmac::Mac::verify`).
    - Check `exp` against current UTC. Reject if expired.
    - Return `session_id` on success.
  - **Step 1g**: Implement `validate_refresh_token`:
    ```rust
    pub fn validate_refresh_token(
        refresh_token: &str,
        redis: &mut impl sap_redis::RedisOps,
    ) -> Result<SessionId, SapError>
    ```
    - Strip `sap_rt_v1.` prefix. Reject if absent.
    - `GET refresh_token:{token_hex}` from Redis.
    - If key missing: invalid/expired → `SapError::Unauthorized`.
    - Parse stored value → `RefreshTokenEntry { session_id }`.
    - Return `session_id`.
  - **Step 1h**: Implement `refresh_access_token`:
    ```rust
    pub fn refresh_access_token(
        refresh_token: &str,
        config: &AuthConfig,
        redis: &mut impl sap_redis::RedisOps,
    ) -> Result<AccessToken, SapError>
    ```
    - Call `validate_refresh_token(refresh_token, redis)` → get `session_id`.
    - Call `mint_access_token_only(session_id, config)` → new access token.
    - Non-rotating for MVP: same refresh token stays valid. Future: rotate on each use.
    - Return new `AccessToken`.
  - **Step 1i**: Implement `revoke_session_tokens`:
    ```rust
    pub fn revoke_session_tokens(
        refresh_token: &str,
        redis: &mut impl sap_redis::RedisOps,
    ) -> Result<(), SapError>
    ```
    - Strip prefix, `DEL refresh_token:{token_hex}` from Redis.
    - Access tokens are stateless (HMAC), so they remain valid until their own expiry. This is an acceptable tradeoff for MVP.
  - **Step 1j**: Error types in `sap-auth/src/error.rs`:
    ```rust
    pub enum AuthError {
        MissingToken,
        InvalidTokenFormat,
        InvalidSignature,
        TokenExpired { expired_at: DateTime<Utc> },
        RefreshTokenNotFound,
        RefreshTokenExpired,
        KeyTooShort { actual: usize, minimum: usize },
        MissingSecret,
    }
    ```
  - **Step 1k**: Tests (written FIRST, before implementation):
    | Test name | Given | When | Then |
    |---|---|---|---|
    | `mint_tokens_produces_valid_pair` | Valid config, fresh session_id | `mint_tokens()` | Access token starts with `sap_at_v1.`, refresh token starts with `sap_rt_v1.` |
    | `validate_access_token_roundtrip` | Minted access token | `validate_access_token()` | Returns original `session_id` |
    | `validate_access_token_expired` | Token with `exp` in the past | `validate_access_token()` | Returns `AuthError::TokenExpired` |
    | `validate_access_token_invalid_signature` | Token signed with different key | `validate_access_token()` | Returns `AuthError::InvalidSignature` |
    | `validate_access_token_missing_prefix` | Token without `sap_at_v1.` | `validate_access_token()` | Returns `AuthError::InvalidTokenFormat` |
    | `validate_access_token_tampered_payload` | Token with modified payload but original sig | `validate_access_token()` | Returns `AuthError::InvalidSignature` |
    | `refresh_token_valid` | Minted refresh token, test Redis | `refresh_access_token()` | Returns new valid access token for same session_id |
    | `refresh_token_not_found` | Nonexistent refresh token | `refresh_access_token()` | Returns `AuthError::RefreshTokenNotFound` |
    | `revoke_session_tokens_removes_key` | Minted refresh token | `revoke_session_tokens()`, then `refresh_access_token()` | Second call returns `AuthError::RefreshTokenNotFound` |
    | `config_from_env_reads_secret` | `SAP_AUTH_SECRET` set in env | `AuthConfig::from_env()` | `signing_key` matches env value as bytes |
    | `config_from_env_reads_secret_file` | `SAP_AUTH_SECRET_FILE` pointing to existing file | `AuthConfig::from_env()` | `signing_key` matches file contents |
    | `config_from_env_panics_on_missing` | Neither env var nor file set | `AuthConfig::from_env()` | Panics with message about missing secret |
    | `config_from_env_rejects_short_key` | Key shorter than 32 bytes | `AuthConfig::from_env()` | Panics with `KeyTooShort` message |

- **Category**: `ultrabrain` | Skills: [`programming`, `security-review`]
- **Verify**: `cargo test -p sap-auth` — all 13 token lifecycle tests pass

---

### Task 2: Axum middleware for Bearer token auth

- **WHERE**: `crates/sap-auth/src/middleware.rs`
- **HOW**:
  - **Step 2a**: Add dependencies: `axum`, `tower`, `tower-layer`, `tower-service`, `http`, `pin-project-lite`, `futures-core`.
  - **Step 2b**: Define `AuthenticatedSession`:
    ```rust
    /// Extracted by AuthLayer from a validated request.
    #[derive(Debug, Clone)]
    pub struct AuthenticatedSession {
        pub session_id: SessionId,
    }
    ```
  - **Step 2c**: Implement `AuthLayer`:
    ```rust
    /// Tower Layer that validates Bearer tokens on every request.
    /// Requires a shared Arc<AuthConfig> for signature verification.
    pub struct AuthLayer {
        config: Arc<AuthConfig>,
    }
    ```
    - On each request: extract `Authorization` header → parse `Bearer <token>` → call `validate_access_token` → inject `AuthenticatedSession` into request extensions.
    - On failure: return 401 with JSON body `{ "error": "unauthorized", "reason": "<specific reason>" }`.
    - Specific reasons: `missing_token`, `invalid_token_format`, `invalid_signature`, `token_expired`.
    - Never leak internal details in error messages (no stack traces, no key material).
  - **Step 2d**: Implement `AuthExtractor`:
    ```rust
    /// Axum extractor (implements FromRequestParts) that retrieves AuthenticatedSession from request extensions.
    /// Returns 401 if not present (middleware didn't run or auth failed).
    pub struct AuthExtractor(pub AuthenticatedSession);
    ```
    - `FromRequestParts<S>` implementation: read `AuthenticatedSession` from `request.extensions()`. If absent → 401.
  - **Step 2e**: Rejection handling:
    - All auth failures return `StatusCode::UNAUTHORIZED` (401).
    - Response body: `application/json` with `{ "error": "unauthorized", "reason": "..." }`.
    - Include `WWW-Authenticate: Bearer` header.
  - **Step 2f**: Tests (with `axum::test` helpers):
    | Test name | Given | Then |
    |---|---|---|
    | `valid_token_extracts_session_id` | Request with valid Bearer token | `AuthExtractor` returns `AuthenticatedSession` with correct `session_id` |
    | `missing_authorization_header` | Request without `Authorization` header | 401, reason: `missing_token` |
    | `wrong_scheme` | Request with `Basic` instead of `Bearer` | 401, reason: `invalid_token_format` |
    | `invalid_signature` | Request with tampered token | 401, reason: `invalid_signature` |
    | `expired_token` | Request with expired access token | 401, reason: `token_expired` |
    | `malformed_bearer_header` | `Authorization: Bearer` (no token value) | 401, reason: `invalid_token_format` |
    | `session_id_present_in_extensions` | Valid token processed | `request.extensions().get::<AuthenticatedSession>()` returns `Some` |
    | `no_extensions_without_layer` | Request without AuthLayer applied | `AuthExtractor` returns 401 |

- **Category**: `unspecified-high` | Skills: [`programming`, `security-review`]
- **Verify**: `cargo test -p sap-auth` — middleware extractor tests pass alongside Task 1 tests

---

### Task 3: WebSocket auth — query param + in-band refresh

- **WHERE**: `crates/sap-auth/src/ws_auth.rs`, `services/live-gateway/src/ws.rs` (extend)
- **HOW**:
  - **Step 3a**: Implement `validate_ws_token` in `sap-auth`:
    ```rust
    /// Validates access token extracted from WebSocket query parameter.
    /// Same HMAC validation as Bearer, but accepts token from query string.
    /// Also validates that the token's session_id matches the URL path session_id.
    pub fn validate_ws_token(
        token: &str,
        expected_session_id: &SessionId,
        config: &AuthConfig,
    ) -> Result<SessionId, SapError>
    ```
    - Calls `validate_access_token(token)` internally.
    - Cross-checks returned `session_id` against `expected_session_id`.
    - Returns `AuthError::InvalidTokenFormat` with reason `session_id_mismatch` if they differ.
  - **Step 3b**: WebSocket upgrade handler in `live-gateway/src/ws.rs`:
    - Extract `access_token` from query string: `?access_token=...`.
    - If missing: return 401, refuse upgrade. Response body: `{ "error": "unauthorized", "reason": "missing_token" }`.
    - Call `validate_ws_token(access_token, &path_session_id, &auth_config)`.
    - On success: store `session_id` in connection state, proceed with 101 upgrade.
    - On failure: return 401, refuse upgrade. Log auth failure at WARN level with reason (no PII).
  - **Step 3c**: In-band `auth_refresh` handler in `live-gateway/src/ws.rs`:
    - On receiving `{ "type": "auth_refresh", "access_token": "<new_token>" }`:
      1. Call `validate_access_token(&new_token)`.
      2. Call `validate_ws_token` to cross-check session_id matches current connection's session.
      3. If valid: update connection's trusted token in `ConnectionState`. Continue uninterrupted. Log INFO: "Token refreshed for session {session_id}".
      4. If invalid (expired, bad sig, session mismatch): log WARN with reason. Keep old token active. Do NOT disconnect. Reply with WS message: `{ "type": "auth_refresh_error", "reason": "..." }`.
      5. Rate limit: no more than 1 refresh per 30 seconds per connection. Exceeding this returns `auth_refresh_error` with `reason: "rate_limited"`.
    - Rationale for never disconnecting on bad refresh: the old token might still be valid. Disconnecting punishes the client for a refresh attempt and breaks the user experience for no security gain. The old token's natural expiry handles the timeout.
  - **Step 3d**: Token expiry awareness:
    - When the access token approaches expiry (within 5 minutes), the WebSocket handler can optionally send a hint: `{ "type": "token_expiring", "expires_in_seconds": 300 }`.
    - This is a hint, not a mandate. Clients may ignore it.
    - The connection itself is NOT closed when the access token expires (WebSocket is connection-level auth, not per-message auth). This matches browser WebSocket behavior where re-authentication on an open connection is impractical.
  - **Step 3e**: Tests:
    | Test name | Given | Then |
    |---|---|---|
    | `ws_connect_with_valid_token` | WebSocket request with valid `?access_token=...` | 101 upgrade, connection established |
    | `ws_connect_without_token` | WebSocket request without `access_token` param | 401, upgrade refused |
    | `ws_connect_with_expired_token` | WebSocket request with expired token | 401, upgrade refused, reason: `token_expired` |
    | `ws_connect_with_session_mismatch` | Token for session-A, connecting to session-B URL | 401, upgrade refused, reason: `session_id_mismatch` |
    | `ws_auth_refresh_with_valid_token` | Connected session, send valid new access token | Connection continues, token updated |
    | `ws_auth_refresh_with_invalid_signature` | Connected session, send tampered token | Old token remains active, error message sent |
    | `ws_auth_refresh_with_expired_token` | Connected session, send expired token | Old token remains active, error message sent |
    | `ws_auth_refresh_session_mismatch` | Connected session, send token for different session | Old token remains active, error message sent |
    | `ws_auth_refresh_rate_limited` | Send 2 refreshes within 30 seconds | Second returns `rate_limited` error |
    | `token_expiring_hint_sent` | Token within 5 min of expiry, connection open | Server sends `{ "type": "token_expiring", ... }` hint |

- **Category**: `unspecified-high` | Skills: [`programming`, `security-review`]
- **Verify**: `cargo test -p live-gateway` — all 10 WebSocket auth scenarios pass

---

### Task 4: POST /v1/auth/refresh endpoint

- **WHERE**: `services/live-gateway/src/routes.rs` (extend)
- **HOW**:
  - **Step 4a**: Define route:
    ```rust
    .route("/v1/auth/refresh", post(refresh_token_handler))
    ```
  - **Step 4b**: Define request/response types:
    ```rust
    #[derive(Deserialize)]
    struct RefreshRequest {
        refresh_token: String,
    }

    #[derive(Serialize)]
    struct RefreshResponse {
        access_token: String,
        access_token_expires_at: String, // ISO 8601
    }

    #[derive(Serialize)]
    struct RefreshError {
        error: String, // "invalid_refresh_token"
        reason: String,
    }
    ```
  - **Step 4c**: Implement `refresh_token_handler`:
    - Extract `RefreshRequest` from JSON body. 400 on parse failure.
    - Call `sap_auth::refresh_access_token(&request.refresh_token, &auth_config, &mut redis)`.
    - On success: compute `access_token_expires_at` = `now + config.access_token_ttl` as ISO 8601. Return 200 with `RefreshResponse`.
    - On `RefreshTokenNotFound` or `RefreshTokenExpired`: return 401 with `{ "error": "invalid_refresh_token", "reason": "..." }`.
    - On other errors: return 500 (internal error, log at ERROR level).
  - **Step 4d**: No `AuthLayer` on this endpoint:
    - The refresh token IS the authentication. Applying Bearer auth would be circular.
    - This endpoint is intentionally unauthenticated by Bearer — it authenticates via the refresh token value itself.
  - **Step 4e**: Rate limiting note:
    - Refreshing is cheap (HMAC signing only, no DB). No hard rate limit needed for MVP.
    - Document in code comment: "Refresh is stateless and cheap. Rate limiting may be added later if abuse is observed."
  - **Step 4f**: Tests:
    | Test name | Given | Then |
    |---|---|---|
    | `refresh_valid_token_returns_new_access` | Valid refresh token in body | 200, new access token, correct expiry |
    | `refresh_expired_token` | Expired refresh token | 401, `error: "invalid_refresh_token"` |
    | `refresh_nonexistent_token` | Random hex string | 401, `error: "invalid_refresh_token"` |
    | `refresh_missing_body` | POST with empty body | 400, parse error |
    | `refresh_malformed_json` | POST with invalid JSON | 400, parse error |
    | `refresh_token_no_prefix` | Token without `sap_rt_v1.` | 401, `error: "invalid_refresh_token"` |

- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p live-gateway` — all 6 refresh endpoint scenarios pass

---

### Task 5: Fallback ingest auth

- **WHERE**: `services/fallback-ingest/src/main.rs`, `services/fallback-ingest/src/auth.rs`
- **HOW**:
  - **Step 5a**: Route setup in `fallback-ingest/src/main.rs`:
    ```rust
    .route("/v1/fallback-ingest/{session_id}/chunks", post(post_chunk))
        .layer(sap_auth::middleware::AuthLayer::new(auth_config.clone()))
    ```
    - Apply `AuthLayer` to the entire fallback-ingest router (or just the authenticated routes if there are public ones).
  - **Step 5b**: Implement session_id cross-check in handler:
    ```rust
    async fn post_chunk(
        auth: AuthExtractor,
        Path(session_id): Path<SessionId>,
        State(state): State<AppState>,
        body: Bytes,
    ) -> Result<impl IntoResponse, AppError> {
        // Cross-check: the token's session_id MUST match the URL path session_id
        if auth.session_id != session_id {
            return Err(AppError::Unauthorized {
                reason: "session_id_mismatch".into(),
            });
        }
        // ... process chunk ...
    }
    ```
    - Rationale: prevent token reuse across sessions. A token minted for session A should not work for endpoint paths referencing session B.
  - **Step 5c**: Error responses:
    - 401 on token validation failure (handled by `AuthLayer`).
    - 401 on session_id mismatch (handled by handler: `{ "error": "unauthorized", "reason": "session_id_mismatch" }`).
    - Never return different status codes (e.g., 403 vs 401) for different auth failure reasons — timing/side-channel avoidance. All auth failures are 401.
  - **Step 5d**: Deliberate simplifications vs live-gateway:
    - No WebSocket → no query param auth needed.
    - No in-band refresh → client uses POST /v1/auth/refresh for new tokens.
    - Stateless HTTP → simpler model, fewer attack surfaces.
    - `AuthLayer` and `AuthExtractor` from sap-auth used directly — no custom auth code in fallback-ingest.
  - **Step 5e**: Tests:
    | Test name | Given | Then |
    |---|---|---|
    | `fallback_ingest_valid_token` | Valid Bearer token with matching session_id | 200, chunk accepted |
    | `fallback_ingest_missing_token` | No Authorization header | 401, reason: `missing_token` |
    | `fallback_ingest_expired_token` | Expired Bearer token | 401, reason: `token_expired` |
    | `fallback_ingest_session_id_mismatch` | Token for session A, URL has session B | 401, reason: `session_id_mismatch` |
    | `fallback_ingest_invalid_signature` | Tampered token | 401, reason: `invalid_signature` |
    | `fallback_ingest_wrong_scheme` | `Basic` instead of `Bearer` | 401, reason: `invalid_token_format` |

- **Category**: `unspecified-high` | Skills: [`programming`, `security-review`]
- **Verify**: `cargo test -p fallback-ingest` — all 6 auth scenarios pass

---

### Task 6: E2E auth integration test

- **WHERE**: `tests/e2e/live_auth.rs`
- **HOW**:
  - Use `sap-testutil` for test fixtures (Redis container, test HTTP server, test WebSocket server).
  - Set `SAP_AUTH_SECRET` to a known test key (64 hex chars) in test environment.
  - Configure short token lifetimes for testability:
    - `access_token_ttl = 5` (5 seconds)
    - `refresh_token_ttl = 30` (30 seconds)
  - **Scenario 1 — Session creation returns token pair**: Create session via API → verify response contains `access_token` starting with `sap_at_v1.`, `refresh_token` starting with `sap_rt_v1.`, and `access_token_expires_at` as valid ISO 8601.
  - **Scenario 2 — WebSocket connect with valid token**: Open WebSocket with `?access_token=<valid_token>` → verify 101 upgrade, receive welcome message.
  - **Scenario 3 — WebSocket connect with invalid token**: Open WebSocket with `?access_token=bogus` → verify 401, upgrade refused.
  - **Scenario 4 — Token refresh flow**: Wait for access token to expire (6 seconds for 5-second TTL) → POST `/v1/auth/refresh` with valid refresh token → receive new access token → new token validates.
  - **Scenario 5 — In-band auth_refresh over WebSocket**: Connect with valid token → send `{ "type": "auth_refresh", "access_token": "<new_valid>" }` → verify connection remains open, no disconnect.
  - **Scenario 6 — submit-for-processing with valid Bearer token**: POST to submit-for-processing with `Authorization: Bearer <valid>` → 202.
  - **Scenario 7 — submit-for-processing with expired token**: POST with expired token → 401, `reason: "token_expired"`.
  - **Scenario 8 — Fallback ingest with valid bearer token**: POST chunk with valid Bearer + matching session_id → 200.
  - **Scenario 9 — Fallback ingest with mismatched session_id**: POST chunk with Bearer (session A) to session B URL → 401, `reason: "session_id_mismatch"`.
  - **Scenario 10 — Refresh with expired refresh token**: Wait for refresh token to expire (31 seconds) → POST `/v1/auth/refresh` → 401, `error: "invalid_refresh_token"`.
  - **Scenario 11 — Token revocation on session expiry**: Create session → revoke → refresh token returns `invalid_refresh_token`.
  - **Scenario 12 — No session_id leak in error responses**: Trigger various auth failures → verify error bodies never contain internal data (actual session IDs, stack traces, key bytes).
  - **Scenario 13 — Concurrent WebSocket connections with different tokens**: Two sessions, two WebSocket connections → each uses own token → cross-connection token validation: using session A's token on session B's WS → 401.

- **Category**: `deep` | Skills: [`programming`, `debugging`, `security-review`]
- **Verify**: `cargo test --test live_auth` — all 13 E2E scenarios pass

---

## Acceptance Criteria

- [ ] Access tokens minted at session creation with default 2h lifetime (configurable via `AuthConfig`)
- [ ] Refresh tokens minted alongside access tokens, valid for 24h (configurable), stored in Redis
- [ ] Access token format: `sap_at_v1.<base64url_payload>.<base64url_hmac_signature>`
- [ ] Refresh token format: `sap_rt_v1.<32_byte_hex_random>`
- [ ] HMAC-SHA256 signature verification: invalid signatures rejected with constant-time comparison
- [ ] Expired tokens rejected with clear error message (no PII leakage)
- [ ] Bearer token auth via `AuthLayer` + `AuthExtractor` on all HTTP endpoints (except auth/refresh)
- [ ] POST /v1/auth/refresh mints new access token from valid refresh token
- [ ] WebSocket auth via query parameter (`?access_token=...`) — browser WebSocket limitation handled
- [ ] In-band `auth_refresh` over WebSocket: valid token accepted without reconnect
- [ ] Invalid `auth_refresh` does NOT disconnect the client — old token remains active
- [ ] Session ID cross-check on fallback ingest (token's session_id must match URL path)
- [ ] Token revocation on session expiry (`revoke_session_tokens` deletes Redis key)
- [ ] Signing key loaded from `SAP_AUTH_SECRET` env var or `SAP_AUTH_SECRET_FILE` mounted secret (never hardcoded)
- [ ] Minimum key length of 32 bytes enforced at startup (panic if shorter)
- [ ] Refresh tokens are non-rotating for MVP (same token reused until expiry)
- [ ] All HTTP auth failures return 401 with consistent JSON error body format
- [ ] No timing side-channels: all auth failures return same status code (401)
- [ ] E2E test covers 13 scenarios including token lifecycle, cross-session protection, error security
- [ ] `cargo test -p sap-auth` passes all token + middleware tests
- [ ] `cargo test -p live-gateway` passes all WebSocket auth + refresh endpoint tests
- [ ] `cargo test -p fallback-ingest` passes all ingress auth tests
- [ ] `cargo test --test live_auth` passes all 13 E2E scenarios

---

## Crate Dependency Graph (post-phase)

```
sap-core (SessionId, SapError)
    └── sap-auth (token mint/validate, middleware, ws_auth)
            ├── live-gateway (Bearer auth on HTTP, WS query param,
            │                 in-band auth_refresh, refresh endpoint)
            └── fallback-ingest (Bearer auth + session_id cross-check)
```

---

## Security Considerations

| Concern | Mitigation |
|---|---|
| Signing key exposure | Loaded from env var or mounted secret file at startup. Never logged. Never in code. Test key is 64 random hex chars, distinct from any production key. |
| Timing attack on HMAC comparison | Use `hmac::Mac::verify` which uses constant-time comparison internally. Never use `==` on raw HMAC bytes. |
| Token replay | Access tokens are bearer tokens — anyone with the token can use it. Mitigated by short TTL (2h default). Refresh tokens are single-use-per-session in Redis. |
| Cross-session token reuse | Both WebSocket handler and fallback-ingest handler cross-check `session_id` from token against URL path `session_id`. Mismatch → 401. |
| Brute-force token guessing | Access token payload contains 256-bit HMAC → 2^256 search space. Refresh token is 256-bit random (32 bytes hex) → 2^256 search space. Both are infeasible to brute-force. |
| Refresh token theft | Stored in Redis with TTL. Non-rotating in MVP means token theft allows continued use until TTL expires. Rotation planned for post-MVP. |
| WebSocket query param logging | Access tokens in query strings will appear in server access logs. Live-gateway MUST redact `access_token` query param from log output. Use a query-string-safe logger or strip before logging. |
| Secret file permissions | `SAP_AUTH_SECRET_FILE` should point to a file with mode `0400` (owner-read only). Document this in deployment docs. Startup should check file permissions and log a WARN if world-readable. |
| Error message information leakage | All auth failures return identical HTTP status (401) and message shape. `reason` field describes the failure category (`missing_token`, `token_expired`, etc.) but never includes actual token values, session IDs, or internal state. |
| In-band WS refresh downgrade | If client sends invalid refresh, server keeps old token. An attacker who compromises the WebSocket cannot extend session lifetime beyond the original token's expiry unless they also have a valid new access token. |

---

## Commit Strategy

Branch: `phase-16-auth`

Atomic commits:

1. `feat(sap-auth): implement HMAC access/refresh token minting and validation`
   - Files: `crates/sap-auth/src/token.rs`, `crates/sap-auth/src/lib.rs`, `crates/sap-auth/src/error.rs`, `crates/sap-auth/Cargo.toml`
   - Contains: `mint_tokens`, `validate_access_token`, `validate_refresh_token`, `refresh_access_token`, `revoke_session_tokens`, `AuthConfig`, token format types, all unit tests (Task 1)

2. `feat(sap-auth): add Axum middleware for Bearer token extraction`
   - Files: `crates/sap-auth/src/middleware.rs`, `crates/sap-auth/Cargo.toml` (add axum/tower deps)
   - Contains: `AuthLayer`, `AuthExtractor`, `AuthenticatedSession`, middleware unit tests (Task 2)

3. `feat(live-gateway): add WebSocket auth via query param and in-band refresh`
   - Files: `crates/sap-auth/src/ws_auth.rs`, `services/live-gateway/src/ws.rs`, `services/live-gateway/Cargo.toml`
   - Contains: `validate_ws_token`, WS upgrade auth, in-band `auth_refresh` handler, WS auth tests (Task 3)

4. `feat(live-gateway): add POST /v1/auth/refresh endpoint`
   - Files: `services/live-gateway/src/routes.rs`
   - Contains: `refresh_token_handler`, request/response types, refresh endpoint tests (Task 4)

5. `feat(fallback-ingest): add Bearer token auth with session_id cross-check`
   - Files: `services/fallback-ingest/src/main.rs`, `services/fallback-ingest/src/auth.rs`
   - Contains: `AuthLayer` integration, session_id cross-check logic, fallback-ingest auth tests (Task 5)

6. `test(e2e): add auth integration test covering all token lifecycle scenarios`
   - Files: `tests/e2e/live_auth.rs`
   - Contains: 13 E2E test scenarios (Task 6)

---

## Post-MVP Roadmap (not in this phase)

| Item | Rationale |
|---|---|
| Rotating refresh tokens | Current MVP reuses same refresh token until expiry. Rotation invalidates old refresh token on each use, limiting theft window. Requires token family tracking in Redis. |
| Refresh token reuse detection | If a stolen refresh token is used after legitimate refresh, detect and revoke entire token family. |
| JWK-based signing (optional) | HMAC is simple and fast. For multi-service auth, JWK with RSA/Ed25519 allows any service to verify tokens without sharing the secret. Trade complexity for operational benefit if needed. |
| Token binding (optional) | Bind tokens to client fingerprint (IP, User-Agent hash) to limit replay across different clients. Adds complexity; only needed if token theft becomes a real threat. |
| Rate limiting on auth/refresh | Currently cheap (stateless HMAC). Add if abuse is observed. |
| Audit logging for token operations | Log mint, refresh, revoke events to a structured audit log (not application log). Needed for compliance in some deployments. |
