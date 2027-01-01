use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use sap_domain::ResourceOwner;
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Store, StoreError};

/// Event types delivered by the initial webhook surface.
pub const EVENT_TYPES: &[&str] = &[
    "job.created",
    "job.started",
    "job.succeeded",
    "job.failed",
    "session.closed",
    "transcript.ready",
    "spend.limit.updated",
    "spend.period.updated",
    "spend.alerts.updated",
    "spend.alert.triggered",
];

/// A destination configured by an app.
#[derive(Debug, Clone)]
pub struct WebhookEndpoint {
    /// Destination identifier.
    pub id: Uuid,
    /// Public HTTPS destination.
    pub url: String,
    /// Event types selected by the app.
    pub event_types: Vec<String>,
    /// `pending`, `active`, or `disabled`.
    pub status: String,
}

/// A delivery and its current state.
#[derive(Debug, Clone)]
pub struct WebhookDelivery {
    /// Delivery identifier.
    pub id: Uuid,
    /// Stable event identifier, reused on manual redelivery.
    pub event_id: Uuid,
    /// Event type.
    pub event_type: String,
    /// Destination receiving this delivery.
    pub endpoint_id: Uuid,
    /// `pending`, `succeeded`, or `failed`.
    pub status: String,
    /// Number of attempts started.
    pub attempts: i32,
    /// Last HTTP status, when a response was received.
    pub last_status: Option<i32>,
    /// Last transport or receiver failure.
    pub last_error: Option<String>,
}

/// A due webhook delivery ready to send.
#[derive(Debug, Clone)]
pub struct ClaimedDelivery {
    /// Delivery identifier.
    pub id: Uuid,
    /// Stable event identifier.
    pub event_id: Uuid,
    /// Event type.
    pub event_type: String,
    /// Event payload.
    pub data: Value,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// Destination URL.
    pub url: String,
    /// Non-expired signing secrets, active first.
    pub secrets: Vec<String>,
    /// Attempt number including this one.
    pub attempts: i32,
    /// Owning tenant.
    pub tenant_id: Uuid,
    /// Owning app, when the event is app-scoped.
    pub app_id: Option<Uuid>,
}

/// A pending HTTP endpoint verification.
#[derive(Debug, Clone)]
pub struct ClaimedVerification {
    /// Destination being verified.
    pub endpoint_id: Uuid,
    /// Destination URL.
    pub url: String,
    /// Random challenge the receiver must echo.
    pub challenge: String,
    /// DNS TXT value required when DNS verification is enabled.
    pub dns_token: Option<String>,
    /// Non-expired signing secrets, active first.
    pub secrets: Vec<String>,
    /// Owning tenant.
    pub tenant_id: Uuid,
    /// Owning app.
    pub app_id: Uuid,
}

/// Resolves the encryption key from an environment value, mounted file, or command.
pub fn encryption_key_from_environment() -> Result<Option<[u8; 32]>, StoreError> {
    let value = std::env::var("SAP_WEBHOOK_ENCRYPTION_KEY").ok();
    let file = std::env::var("SAP_WEBHOOK_ENCRYPTION_KEY_FILE").ok();
    let command = std::env::var("SAP_WEBHOOK_ENCRYPTION_KEY_COMMAND").ok();
    resolve_encryption_key(
        value,
        file,
        command,
        |path| std::fs::read_to_string(path).map_err(|error| error.to_string()),
        |command| {
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .output()
                .map_err(|error| error.to_string())?;
            if !output.status.success() {
                return Err(format!("key command exited with {}", output.status));
            }
            String::from_utf8(output.stdout).map_err(|error| error.to_string())
        },
    )
}

fn resolve_encryption_key(
    value: Option<String>,
    file: Option<String>,
    command: Option<String>,
    read_file: impl FnOnce(&str) -> Result<String, String>,
    run_command: impl FnOnce(&str) -> Result<String, String>,
) -> Result<Option<[u8; 32]>, StoreError> {
    let count = [value.is_some(), file.is_some(), command.is_some()]
        .into_iter()
        .filter(|present| *present)
        .count();
    if count > 1 {
        return Err(StoreError::Configuration(
            "set only one of SAP_WEBHOOK_ENCRYPTION_KEY, _FILE, or _COMMAND".into(),
        ));
    }
    let raw = if let Some(value) = value {
        value
    } else if let Some(path) = file {
        read_file(&path).map_err(StoreError::Configuration)?
    } else if let Some(command) = command {
        run_command(&command).map_err(StoreError::Configuration)?
    } else {
        return Ok(None);
    };
    parse_encryption_key(raw.trim()).map(Some)
}

/// Parses a 64-character hexadecimal webhook encryption key.
pub fn parse_encryption_key(value: &str) -> Result<[u8; 32], StoreError> {
    if value.len() != 64 {
        return Err(StoreError::Configuration(
            "SAP_WEBHOOK_ENCRYPTION_KEY must be 64 hexadecimal characters".into(),
        ));
    }
    let mut key = [0_u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).map_err(|_| {
            StoreError::Configuration(
                "SAP_WEBHOOK_ENCRYPTION_KEY must be 64 hexadecimal characters".into(),
            )
        })?;
    }
    Ok(key)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn decode_hex(value: &str) -> Result<Vec<u8>, StoreError> {
    if !value.len().is_multiple_of(2) {
        return Err(StoreError::InvalidData("invalid ciphertext".into()));
    }
    (0..value.len() / 2)
        .map(|index| {
            u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
                .map_err(|_| StoreError::InvalidData("invalid ciphertext".into()))
        })
        .collect()
}

impl Store {
    /// Encrypts a webhook secret for storage or for an idempotent transaction.
    pub fn encrypt_webhook_secret(&self, secret: &str) -> Result<String, StoreError> {
        let Some(key) = self.webhook_key else {
            return Err(StoreError::Configuration(
                "SAP_WEBHOOK_ENCRYPTION_KEY is required to store webhook secrets".into(),
            ));
        };
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|error| StoreError::Configuration(error.to_string()))?;
        let uuid = Uuid::new_v4();
        let nonce_bytes = &uuid.as_bytes()[..12];
        let nonce = Nonce::try_from(nonce_bytes)
            .map_err(|_| StoreError::InvalidData("invalid webhook secret nonce".into()))?;
        let encrypted = cipher
            .encrypt(&nonce, secret.as_bytes())
            .map_err(|_| StoreError::InvalidData("failed to encrypt webhook secret".into()))?;
        let mut bytes = nonce_bytes.to_vec();
        bytes.extend_from_slice(&encrypted);
        Ok(format!("v1:{}", encode_hex(&bytes)))
    }

    fn decrypt_webhook_secret(&self, value: &str) -> Result<String, StoreError> {
        let Some(key) = self.webhook_key else {
            return Err(StoreError::Configuration(
                "SAP_WEBHOOK_ENCRYPTION_KEY is required to read webhook secrets".into(),
            ));
        };
        let value = value
            .strip_prefix("v1:")
            .ok_or_else(|| StoreError::InvalidData("unsupported webhook secret format".into()))?;
        let bytes = decode_hex(value)?;
        if bytes.len() < 13 {
            return Err(StoreError::InvalidData(
                "invalid webhook secret ciphertext".into(),
            ));
        }
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|error| StoreError::Configuration(error.to_string()))?;
        let nonce = Nonce::try_from(&bytes[..12])
            .map_err(|_| StoreError::InvalidData("invalid webhook secret nonce".into()))?;
        let plain = cipher
            .decrypt(&nonce, &bytes[12..])
            .map_err(|_| StoreError::InvalidData("failed to decrypt webhook secret".into()))?;
        String::from_utf8(plain)
            .map_err(|_| StoreError::InvalidData("webhook secret was not UTF-8".into()))
    }

    /// Creates a pending destination and its first signing secret.
    #[tracing::instrument(level = "debug", skip_all, fields(endpoint_id = %id))]
    pub async fn create_webhook_endpoint(
        &self,
        owner: ResourceOwner,
        id: Uuid,
        url: &str,
        event_types: &[String],
        secret: &str,
    ) -> Result<WebhookEndpoint, StoreError> {
        let encrypted = self.encrypt_webhook_secret(secret)?;
        let mut tx = self.pool.begin().await?;
        create_webhook_endpoint_tx(&mut tx, owner, id, url, event_types, &encrypted).await?;
        tx.commit().await?;
        Ok(WebhookEndpoint {
            id,
            url: url.to_owned(),
            event_types: event_types.to_vec(),
            status: "pending".into(),
        })
    }

    /// Lists destinations owned by an app.
    pub async fn list_webhook_endpoints(
        &self,
        owner: ResourceOwner,
    ) -> Result<Vec<WebhookEndpoint>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, url, event_types, status FROM webhook_endpoints \
             WHERE tenant_id = $1 AND app_id = $2 ORDER BY created_at",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(WebhookEndpoint {
                    id: row.try_get("id")?,
                    url: row.try_get("url")?,
                    event_types: row.try_get("event_types")?,
                    status: row.try_get("status")?,
                })
            })
            .collect()
    }

    /// Deletes a destination owned by an app.
    pub async fn delete_webhook_endpoint(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "DELETE FROM webhook_endpoints \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Queues a fresh challenge for a pending destination.
    pub async fn verify_webhook_endpoint(
        &self,
        owner: ResourceOwner,
        id: Uuid,
        challenge: &str,
        dns_token: &str,
    ) -> Result<Option<String>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let url = verify_webhook_endpoint_tx(&mut tx, owner, id, challenge, dns_token).await?;
        tx.commit().await?;
        Ok(url)
    }

    /// Retires existing secrets after an overlap and adds a new active secret.
    pub async fn rotate_webhook_secret(
        &self,
        owner: ResourceOwner,
        id: Uuid,
        secret: &str,
    ) -> Result<bool, StoreError> {
        let encrypted = self.encrypt_webhook_secret(secret)?;
        let mut tx = self.pool.begin().await?;
        let rotated = rotate_webhook_secret_tx(&mut tx, owner, id, &encrypted).await?;
        tx.commit().await?;
        Ok(rotated)
    }

    /// Returns a destination's URL and current secrets.
    pub async fn webhook_endpoint_target(
        &self,
        endpoint_id: Uuid,
    ) -> Result<Option<(String, Vec<String>)>, StoreError> {
        let url: Option<String> =
            sqlx::query_scalar("SELECT url FROM webhook_endpoints WHERE id = $1")
                .bind(endpoint_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(url) = url else {
            return Ok(None);
        };
        let secrets: Vec<String> = sqlx::query_scalar(
            "SELECT secret FROM webhook_secrets \
             WHERE endpoint_id = $1 AND (expires_at IS NULL OR expires_at > now()) \
             ORDER BY expires_at NULLS FIRST, created_at DESC",
        )
        .bind(endpoint_id)
        .fetch_all(&self.pool)
        .await?;
        let secrets = secrets
            .iter()
            .map(|secret| self.decrypt_webhook_secret(secret))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some((url, secrets)))
    }

    /// Claims the next due verification challenge.
    pub async fn claim_webhook_verification(
        &self,
    ) -> Result<Option<ClaimedVerification>, StoreError> {
        let row = sqlx::query(
            "WITH next AS ( \
                 SELECT endpoint_id FROM webhook_endpoint_challenges \
                 WHERE next_attempt_at <= now() ORDER BY next_attempt_at \
                 LIMIT 1 FOR UPDATE SKIP LOCKED \
             ) \
             UPDATE webhook_endpoint_challenges c \
             SET attempts = c.attempts + 1, next_attempt_at = now() + interval '60 seconds' \
             FROM next WHERE c.endpoint_id = next.endpoint_id \
             RETURNING c.endpoint_id, c.challenge, c.dns_token",
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let endpoint_id: Uuid = row.try_get("endpoint_id")?;
        let challenge: String = row.try_get("challenge")?;
        let dns_token: Option<String> = row.try_get("dns_token")?;
        let Some((url, secrets)) = self.webhook_endpoint_target(endpoint_id).await? else {
            return Ok(None);
        };
        let owner_row =
            sqlx::query("SELECT tenant_id, app_id FROM webhook_endpoints WHERE id = $1")
                .bind(endpoint_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(Some(ClaimedVerification {
            endpoint_id,
            url,
            challenge,
            dns_token,
            secrets,
            tenant_id: owner_row.try_get("tenant_id")?,
            app_id: owner_row.try_get("app_id")?,
        }))
    }

    /// Marks a destination active after an exact challenge echo.
    pub async fn complete_webhook_verification(&self, endpoint_id: Uuid) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE webhook_endpoints SET status = 'active', verified_at = now(), \
                 updated_at = now() WHERE id = $1 AND status = 'pending'",
        )
        .bind(endpoint_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM webhook_endpoint_challenges WHERE endpoint_id = $1")
            .bind(endpoint_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records a failed verification attempt for retry.
    pub async fn fail_webhook_verification(
        &self,
        endpoint_id: Uuid,
        error: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE webhook_endpoint_challenges \
             SET next_attempt_at = now() + least(make_interval(secs => 3600), \
                 make_interval(secs => 30 * power(2, least(attempts, 7)))) , \
                 last_error = $2 \
             WHERE endpoint_id = $1",
        )
        .bind(endpoint_id)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Lists recent deliveries owned by an app.
    pub async fn list_webhook_deliveries(
        &self,
        owner: ResourceOwner,
        endpoint_id: Option<Uuid>,
    ) -> Result<Vec<WebhookDelivery>, StoreError> {
        let rows = sqlx::query(
            "SELECT d.id, d.event_id, e.event_type, d.endpoint_id, d.status, d.attempts, \
                    d.last_status, d.last_error \
             FROM webhook_deliveries d \
             JOIN webhook_events e ON e.id = d.event_id \
             JOIN webhook_endpoints p ON p.id = d.endpoint_id \
             WHERE p.tenant_id = $1 AND p.app_id = $2 \
               AND ($3::uuid IS NULL OR d.endpoint_id = $3) \
             ORDER BY d.created_at DESC LIMIT 200",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(endpoint_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(WebhookDelivery {
                    id: row.try_get("id")?,
                    event_id: row.try_get("event_id")?,
                    event_type: row.try_get("event_type")?,
                    endpoint_id: row.try_get("endpoint_id")?,
                    status: row.try_get("status")?,
                    attempts: row.try_get("attempts")?,
                    last_status: row.try_get("last_status")?,
                    last_error: row.try_get("last_error")?,
                })
            })
            .collect()
    }

    /// Creates a fresh delivery for an existing event and destination.
    pub async fn redeliver_webhook(
        &self,
        owner: ResourceOwner,
        delivery_id: Uuid,
    ) -> Result<Option<Uuid>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let id = redeliver_webhook_tx(&mut tx, owner, delivery_id).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Claims and leases the next due delivery.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn claim_webhook_delivery(&self) -> Result<Option<ClaimedDelivery>, StoreError> {
        let row = sqlx::query(
            "WITH next AS ( \
                 SELECT d.id FROM webhook_deliveries d \
                 JOIN webhook_endpoints p ON p.id = d.endpoint_id \
                 WHERE d.status = 'pending' AND d.next_attempt_at <= now() \
                   AND p.status = 'active' \
                 ORDER BY d.next_attempt_at LIMIT 1 FOR UPDATE OF d SKIP LOCKED \
             ) \
             UPDATE webhook_deliveries d \
             SET attempts = d.attempts + 1, next_attempt_at = now() + interval '5 minutes' \
             FROM next WHERE d.id = next.id \
             RETURNING d.id, d.event_id, d.endpoint_id, d.attempts",
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let id: Uuid = row.try_get("id")?;
        let event_id: Uuid = row.try_get("event_id")?;
        let endpoint_id: Uuid = row.try_get("endpoint_id")?;
        let attempts: i32 = row.try_get("attempts")?;
        let event = sqlx::query(
            "SELECT event_type, data, tenant_id, app_id, \
                 to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at \
             FROM webhook_events WHERE id = $1",
        )
            .bind(event_id)
            .fetch_one(&self.pool)
            .await?;
        let Some((url, secrets)) = self.webhook_endpoint_target(endpoint_id).await? else {
            return Ok(None);
        };
        Ok(Some(ClaimedDelivery {
            id,
            event_id,
            event_type: event.try_get("event_type")?,
            data: event.try_get("data")?,
            created_at: event.try_get("created_at")?,
            url,
            secrets,
            attempts,
            tenant_id: event.try_get("tenant_id")?,
            app_id: event.try_get("app_id")?,
        }))
    }

    /// Records a successful delivery attempt.
    #[tracing::instrument(level = "debug", skip_all, fields(delivery_id = %delivery_id))]
    pub async fn succeed_webhook_delivery(
        &self,
        delivery_id: Uuid,
        status: u16,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE webhook_deliveries \
             SET status = 'succeeded', last_status = $2, last_error = NULL, \
                 delivered_at = now(), next_attempt_at = now() \
             WHERE id = $1",
        )
        .bind(delivery_id)
        .bind(i32::from(status))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records a failed delivery attempt and schedules another attempt.
    ///
    /// Retries are bounded by a 72-hour window from delivery creation.
    #[tracing::instrument(level = "debug", skip_all, fields(delivery_id = %delivery_id))]
    pub async fn fail_webhook_delivery(
        &self,
        delivery_id: Uuid,
        status: Option<u16>,
        error: &str,
        retry_after: Option<Duration>,
    ) -> Result<(), StoreError> {
        let row = sqlx::query(
            "SELECT attempts, \
                    GREATEST(EXTRACT(EPOCH FROM \
                        (created_at + interval '72 hours' - now()))::bigint, 0) \
                        AS remaining_seconds \
             FROM webhook_deliveries WHERE id = $1",
        )
        .bind(delivery_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(());
        };
        let attempts: i32 = row.try_get("attempts")?;
        let remaining = row.try_get::<i64, _>("remaining_seconds")?.max(0);
        let failed = remaining == 0;
        let remaining = Duration::from_secs(
            u64::try_from(remaining)
                .map_err(|_| StoreError::InvalidData("invalid remaining window".into()))?,
        );
        let exponent = u32::try_from(attempts.saturating_sub(1).clamp(0, 10)).unwrap_or(0);
        let backoff = Duration::from_secs(30_u64.saturating_mul(1_u64 << exponent).min(21_600));
        let delay = retry_after.unwrap_or(backoff).min(remaining);
        let seconds = i64::try_from(delay.as_secs()).unwrap_or(21_600);
        sqlx::query(
            "UPDATE webhook_deliveries \
             SET status = CASE WHEN $2 THEN 'failed' ELSE 'pending' END, \
                 last_status = $3, last_error = $4, \
                 next_attempt_at = CASE WHEN $2 THEN next_attempt_at \
                     ELSE now() + ($5 * interval '1 second') END \
             WHERE id = $1",
        )
        .bind(delivery_id)
        .bind(failed)
        .bind(status.map(i32::from))
        .bind(error)
        .bind(seconds)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Deletes terminal webhook deliveries and unreferenced events older than `retention`.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn prune_webhook_history(&self, retention: Duration) -> Result<u64, StoreError> {
        let seconds = i64::try_from(retention.as_secs())
            .map_err(|_| StoreError::Validation("webhook retention is too long".into()))?;
        let mut tx = self.pool.begin().await?;
        let deliveries = sqlx::query(
            "DELETE FROM webhook_deliveries \
             WHERE status <> 'pending' \
               AND created_at < now() - ($1 * interval '1 second')",
        )
        .bind(seconds)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let events = sqlx::query(
            "DELETE FROM webhook_events e \
             WHERE e.created_at < now() - ($1 * interval '1 second') \
               AND NOT EXISTS ( \
                   SELECT 1 FROM webhook_deliveries d \
                   WHERE d.event_id = e.id AND d.status = 'pending' \
               )",
        )
        .bind(seconds)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(deliveries + events)
    }
}

/// Inserts a destination and its encrypted signing secret in an existing transaction.
pub async fn create_webhook_endpoint_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: Uuid,
    url: &str,
    event_types: &[String],
    encrypted_secret: &str,
) -> Result<(), StoreError> {
    validate_event_types(event_types)?;
    sqlx::query(
        "INSERT INTO webhook_endpoints \
         (id, tenant_id, app_id, url, event_types) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(url)
    .bind(event_types)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO webhook_secrets (id, endpoint_id, secret) VALUES ($1, $2, $3)")
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(encrypted_secret)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Queues a verification challenge inside an existing transaction.
pub async fn verify_webhook_endpoint_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: Uuid,
    challenge: &str,
    dns_token: &str,
) -> Result<Option<String>, StoreError> {
    let row = sqlx::query(
        "SELECT status, url FROM webhook_endpoints \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
    )
    .bind(id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let status: String = row.try_get("status")?;
    if status != "pending" {
        return Ok(None);
    }
    let url: String = row.try_get("url")?;
    sqlx::query(
        "INSERT INTO webhook_endpoint_challenges (endpoint_id, challenge, dns_token) \
         VALUES ($1, $2, $3) \
         ON CONFLICT (endpoint_id) DO UPDATE SET challenge = $2, dns_token = $3, attempts = 0, \
             next_attempt_at = now(), last_error = NULL",
    )
    .bind(id)
    .bind(challenge)
    .bind(dns_token)
    .execute(&mut **tx)
    .await?;
    Ok(Some(url))
}

/// Rotates a destination's signing secret inside an existing transaction.
pub async fn rotate_webhook_secret_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: Uuid,
    encrypted_secret: &str,
) -> Result<bool, StoreError> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM webhook_endpoints \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3)",
    )
    .bind(id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(&mut **tx)
    .await?;
    if !exists {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE webhook_secrets SET expires_at = now() + interval '24 hours' \
         WHERE endpoint_id = $1 AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO webhook_secrets (id, endpoint_id, secret) VALUES ($1, $2, $3)")
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(encrypted_secret)
        .execute(&mut **tx)
        .await?;
    Ok(true)
}

/// Creates a fresh delivery inside an existing transaction.
pub async fn redeliver_webhook_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    delivery_id: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    let row = sqlx::query(
        "SELECT d.event_id, d.endpoint_id FROM webhook_deliveries d \
         JOIN webhook_endpoints p ON p.id = d.endpoint_id \
         WHERE d.id = $1 AND p.tenant_id = $2 AND p.app_id = $3 AND p.status = 'active'",
    )
    .bind(delivery_id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO webhook_deliveries (id, event_id, endpoint_id) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(row.try_get::<Uuid, _>("event_id")?)
        .bind(row.try_get::<Uuid, _>("endpoint_id")?)
        .execute(&mut **tx)
        .await?;
    Ok(Some(id))
}

/// Inserts an event and its fanout deliveries inside the owning transaction.
pub async fn emit_webhook_event_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    event_type: &str,
    data: Value,
) -> Result<Uuid, StoreError> {
    let event_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO webhook_events (id, tenant_id, app_id, event_type, data) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(event_id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(event_type)
    .bind(data)
    .execute(&mut **tx)
    .await?;
    let endpoint_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM webhook_endpoints \
         WHERE tenant_id = $1 AND app_id = $2 AND status = 'active' \
           AND $3 = ANY(event_types)",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(event_type)
    .fetch_all(&mut **tx)
    .await?;
    for endpoint_id in endpoint_ids {
        sqlx::query(
            "INSERT INTO webhook_deliveries (id, event_id, endpoint_id) VALUES ($1, $2, $3)",
        )
        .bind(Uuid::now_v7())
        .bind(event_id)
        .bind(endpoint_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(event_id)
}

/// Inserts a tenant-scoped event delivered to every active endpoint in the tenant.
pub async fn emit_tenant_webhook_event_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: sap_domain::TenantId,
    event_type: &str,
    data: Value,
) -> Result<Uuid, StoreError> {
    let event_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO webhook_events (id, tenant_id, app_id, event_type, data) \
         VALUES ($1, $2, NULL, $3, $4)",
    )
    .bind(event_id)
    .bind(tenant_id.0)
    .bind(event_type)
    .bind(data)
    .execute(&mut **tx)
    .await?;
    let endpoint_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM webhook_endpoints \
         WHERE tenant_id = $1 AND status = 'active' \
           AND $2 = ANY(event_types)",
    )
    .bind(tenant_id.0)
    .bind(event_type)
    .fetch_all(&mut **tx)
    .await?;
    for endpoint_id in endpoint_ids {
        sqlx::query(
            "INSERT INTO webhook_deliveries (id, event_id, endpoint_id) VALUES ($1, $2, $3)",
        )
        .bind(Uuid::now_v7())
        .bind(event_id)
        .bind(endpoint_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(event_id)
}

fn validate_event_types(event_types: &[String]) -> Result<(), StoreError> {
    if event_types.is_empty() {
        return Err(StoreError::Validation(
            "event_types must contain at least one event type".into(),
        ));
    }
    if let Some(unknown) = event_types
        .iter()
        .find(|event_type| !EVENT_TYPES.contains(&event_type.as_str()))
    {
        return Err(StoreError::Validation(format!(
            "unknown webhook event type '{unknown}'"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::resolve_encryption_key;

    const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    #[test]
    fn key_sources_are_mutually_exclusive_and_trimmed() {
        assert_eq!(
            resolve_encryption_key(None, None, None, |_| unreachable!(), |_| unreachable!())
                .unwrap(),
            None
        );
        assert_eq!(
            resolve_encryption_key(
                None,
                None,
                Some("read-command".into()),
                |_| unreachable!(),
                |_| Ok(format!("{KEY}\n")),
            )
            .unwrap(),
            Some([0x11; 32])
        );
        assert_eq!(
            resolve_encryption_key(
                None,
                Some("/run/secret".into()),
                None,
                |path| {
                    assert_eq!(path, "/run/secret");
                    Ok(format!(" {KEY}\n"))
                },
                |_| unreachable!(),
            )
            .unwrap(),
            Some([0x11; 32])
        );
        assert!(
            resolve_encryption_key(
                Some(KEY.into()),
                Some("/run/secret".into()),
                None,
                |_| unreachable!(),
                |_| unreachable!(),
            )
            .unwrap_err()
            .to_string()
            .contains("set only one")
        );
        assert!(
            resolve_encryption_key(
                None,
                None,
                Some("bad".into()),
                |_| unreachable!(),
                |_| Err("command failed".into()),
            )
            .unwrap_err()
            .to_string()
            .contains("command failed")
        );
    }
}
