//! Durable email outbox, encrypted addresses, suppressions, and delivery statistics.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use sap_domain::cost::parse_decimal;
use sap_domain::{OverheadCause, TenantId, UsageQuality};
use sha2::Sha256;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::ledger::append_usage_tx;
use crate::{NewUsageRecord, Store, StoreError};

type HmacSha256 = Hmac<Sha256>;

/// Maximum delivery attempts before a temporary failure becomes terminal.
pub const MAX_EMAIL_ATTEMPTS: i32 = 12;
/// Delivery retry window from outbox insertion.
pub const EMAIL_RETRY_WINDOW_HOURS: i64 = 72;

/// Delivery priority for queued email. Lower values are sent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailPriority {
    /// Address verification and other messages the recipient must receive.
    Verification,
    /// Security notices and account messages.
    Security,
    /// Normal transactional messages.
    Transactional,
    /// Alerts and optional notifications.
    Alert,
}

impl EmailPriority {
    /// Returns the stored priority value; lower values are claimed first.
    #[must_use]
    pub const fn value(self) -> i16 {
        match self {
            Self::Verification => 0,
            Self::Security => 1,
            Self::Transactional => 2,
            Self::Alert => 3,
        }
    }
}

/// A new email queued in the outbox.
#[derive(Clone)]
pub struct NewEmailMessage {
    /// Stable idempotency key for this logical message.
    pub idempotency_key: String,
    /// Owning tenant for admin statistics; `None` for deployment notices.
    pub tenant_id: Option<TenantId>,
    /// Fixed message type used for statistics and policy.
    pub message_type: String,
    /// Provider delivery priority.
    pub priority: EmailPriority,
    /// Recipient address in plaintext; encrypted before storage.
    pub recipient: String,
    /// Subject line without CR/LF characters.
    pub subject: String,
    /// Plain-text body.
    pub text_body: String,
    /// Optional HTML body.
    pub html_body: Option<String>,
    /// Attachment payload bytes used for cost accounting.
    pub attachment_bytes: u64,
}

impl fmt::Debug for NewEmailMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NewEmailMessage")
            .field("idempotency_key", &self.idempotency_key)
            .field("tenant_id", &self.tenant_id)
            .field("message_type", &self.message_type)
            .field("priority", &self.priority)
            .field("recipient", &"[redacted]")
            .field("subject", &"[redacted]")
            .field("attachment_bytes", &self.attachment_bytes)
            .finish()
    }
}

/// A claimed outbox message ready for delivery.
#[derive(Clone)]
pub struct ClaimedEmail {
    /// Outbox row identifier.
    pub id: Uuid,
    /// Owning tenant, when any.
    pub tenant_id: Option<TenantId>,
    /// Fixed message type.
    pub message_type: String,
    /// Priority.
    pub priority: i16,
    /// Decrypted recipient address.
    pub recipient: String,
    /// Subject line.
    pub subject: String,
    /// Plain-text body.
    pub text_body: String,
    /// Optional HTML body.
    pub html_body: Option<String>,
    /// Attachment payload bytes.
    pub attachment_bytes: u64,
    /// Attempt number including this claim.
    pub attempts: i32,
}

impl fmt::Debug for ClaimedEmail {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClaimedEmail")
            .field("id", &self.id)
            .field("tenant_id", &self.tenant_id)
            .field("message_type", &self.message_type)
            .field("priority", &self.priority)
            .field("recipient", &"[redacted]")
            .field("subject", &"[redacted]")
            .field("attempts", &self.attempts)
            .finish()
    }
}

/// Whether a delivery failure should be retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailFailureKind {
    /// Temporary provider, network, or rate-limit failure.
    Temporary,
    /// Permanent provider or message failure; stop retrying.
    Permanent,
}

/// One bounce or complaint suppression record without the address.
#[derive(Debug, Clone)]
pub struct EmailSuppressionRecord {
    /// Keyed hash of the normalized address.
    pub address_hash: String,
    /// `bounce` or `complaint`.
    pub reason: String,
    /// Provider message ID that produced the event, when known.
    pub provider_message_id: Option<String>,
    /// Creation timestamp in RFC 3339 UTC text.
    pub created_at: String,
    /// Last update timestamp in RFC 3339 UTC text.
    pub updated_at: String,
    /// Clearing timestamp, when the suppression is inactive.
    pub cleared_at: Option<String>,
}

/// Filters for admin email delivery statistics.
#[derive(Debug, Clone, Default)]
pub struct EmailStatsFilter {
    /// Restrict to one tenant.
    pub tenant_id: Option<TenantId>,
    /// Restrict to one message type.
    pub message_type: Option<String>,
    /// Include messages/events at or after this RFC 3339 timestamp.
    pub after: Option<String>,
    /// Include messages/events before this RFC 3339 timestamp.
    pub before: Option<String>,
}

/// Aggregated outbox and cost statistics for one message type and tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailStatsRow {
    /// Fixed message type.
    pub message_type: String,
    /// Owning tenant, when any.
    pub tenant_id: Option<Uuid>,
    /// Total outbox rows.
    pub total: i64,
    /// Rows still queued or retrying.
    pub pending: i64,
    /// Rows the provider accepted.
    pub sent: i64,
    /// Rows permanently failed.
    pub failed: i64,
    /// Rows blocked because the recipient is suppressed.
    pub blocked: i64,
    /// Total delivery attempts started.
    pub attempts: i64,
    /// Rows with a provider bounce event.
    pub bounced: i64,
    /// Rows with a provider complaint event.
    pub complained: i64,
    /// Admin-only raw cost from the cost engine.
    pub cost_usd: Decimal,
}

/// Resolves the email encryption key from an environment value, mounted file, or command.
pub fn encryption_key_from_environment() -> Result<Option<[u8; 32]>, StoreError> {
    let value = std::env::var("SAP_EMAIL_ENCRYPTION_KEY").ok();
    let file = std::env::var("SAP_EMAIL_ENCRYPTION_KEY_FILE").ok();
    let command = std::env::var("SAP_EMAIL_ENCRYPTION_KEY_COMMAND").ok();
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
            "set only one of SAP_EMAIL_ENCRYPTION_KEY, _FILE, or _COMMAND".into(),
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

/// Parses a 64-character hexadecimal email encryption key.
pub fn parse_encryption_key(value: &str) -> Result<[u8; 32], StoreError> {
    if value.len() != 64 {
        return Err(StoreError::Configuration(
            "SAP_EMAIL_ENCRYPTION_KEY must be 64 hexadecimal characters".into(),
        ));
    }
    let mut key = [0_u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).map_err(|_| {
            StoreError::Configuration(
                "SAP_EMAIL_ENCRYPTION_KEY must be 64 hexadecimal characters".into(),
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

/// Normalizes and validates a single bare email address.
pub fn normalize_email_address(value: &str) -> Result<String, StoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 320
        || trimmed
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
        || trimmed.contains(['<', '>', ',', ';', '"'])
    {
        return Err(StoreError::Validation("invalid email address".into()));
    }
    let mut parts = trimmed.split('@');
    let local = parts.next().unwrap_or_default();
    let domain = parts.next().unwrap_or_default();
    if parts.next().is_some()
        || local.is_empty()
        || domain.is_empty()
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains("..")
    {
        return Err(StoreError::Validation("invalid email address".into()));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Replaces email-address-looking tokens in provider errors before storage or logs.
#[must_use]
pub fn redact_email_addresses(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut token = String::new();
    let flush = |token: &mut String, output: &mut String| {
        if token.contains('@') && token.contains('.') {
            output.push_str("[redacted]");
        } else {
            output.push_str(token);
        }
        token.clear();
    };
    for character in value.chars() {
        if character.is_whitespace()
            || matches!(character, '<' | '>' | '(' | ')' | ',' | ';' | '"' | '\'')
        {
            flush(&mut token, &mut output);
            output.push(character);
        } else {
            token.push(character);
        }
    }
    flush(&mut token, &mut output);
    output
}

impl Store {
    /// Encrypts an email address for storage.
    pub fn encrypt_email_address(&self, address: &str) -> Result<String, StoreError> {
        let Some(key) = self.email_key else {
            return Err(StoreError::Configuration(
                "SAP_EMAIL_ENCRYPTION_KEY is required to store email addresses".into(),
            ));
        };
        let normalized = normalize_email_address(address)?;
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|error| StoreError::Configuration(error.to_string()))?;
        let uuid = Uuid::new_v4();
        let nonce_bytes = &uuid.as_bytes()[..12];
        let nonce = Nonce::try_from(nonce_bytes)
            .map_err(|_| StoreError::InvalidData("invalid email nonce".into()))?;
        let encrypted = cipher
            .encrypt(&nonce, normalized.as_bytes())
            .map_err(|_| StoreError::InvalidData("failed to encrypt email address".into()))?;
        let mut bytes = nonce_bytes.to_vec();
        bytes.extend_from_slice(&encrypted);
        Ok(format!("v1:{}", encode_hex(&bytes)))
    }

    pub(crate) fn decrypt_email_address(&self, value: &str) -> Result<String, StoreError> {
        let Some(key) = self.email_key else {
            return Err(StoreError::Configuration(
                "SAP_EMAIL_ENCRYPTION_KEY is required to read email addresses".into(),
            ));
        };
        let value = value
            .strip_prefix("v1:")
            .ok_or_else(|| StoreError::InvalidData("unsupported email address format".into()))?;
        let bytes = decode_hex(value)?;
        if bytes.len() < 13 {
            return Err(StoreError::InvalidData(
                "invalid email address ciphertext".into(),
            ));
        }
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|error| StoreError::Configuration(error.to_string()))?;
        let nonce = Nonce::try_from(&bytes[..12])
            .map_err(|_| StoreError::InvalidData("invalid email nonce".into()))?;
        let plain = cipher
            .decrypt(&nonce, &bytes[12..])
            .map_err(|_| StoreError::InvalidData("failed to decrypt email address".into()))?;
        String::from_utf8(plain)
            .map_err(|_| StoreError::InvalidData("email address was not UTF-8".into()))
    }

    /// Computes the keyed hash used for suppression matching and outbox lookups.
    pub fn email_address_hash(&self, address: &str) -> Result<String, StoreError> {
        let Some(key) = self.email_key else {
            return Err(StoreError::Configuration(
                "SAP_EMAIL_ENCRYPTION_KEY is required to hash email addresses".into(),
            ));
        };
        let normalized = normalize_email_address(address)?;
        let mut mac = HmacSha256::new_from_slice(&key)
            .map_err(|error| StoreError::Configuration(error.to_string()))?;
        mac.update(normalized.as_bytes());
        Ok(encode_hex(&mac.finalize().into_bytes()))
    }

    /// Queues an email in an existing transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn enqueue_email_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        message: &NewEmailMessage,
    ) -> Result<Uuid, StoreError> {
        validate_message(message)?;
        let normalized = normalize_email_address(&message.recipient)?;
        let recipient_hash = self.email_address_hash(&normalized)?;
        let suppressed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM email_suppressions \
             WHERE address_hash = $1 AND cleared_at IS NULL)",
        )
        .bind(&recipient_hash)
        .fetch_one(&mut **tx)
        .await?;
        if suppressed {
            return Err(StoreError::Conflict(
                "recipient address is suppressed after a bounce or complaint".into(),
            ));
        }
        let ciphertext = self.encrypt_email_address(&normalized)?;
        let id = Uuid::now_v7();
        let inserted = sqlx::query(
            "INSERT INTO email_outbox \
             (id, idempotency_key, tenant_id, message_type, priority, recipient_ciphertext, \
              recipient_hash, subject, text_body, html_body, attachment_bytes) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
             ON CONFLICT (idempotency_key) DO NOTHING RETURNING id",
        )
        .bind(id)
        .bind(&message.idempotency_key)
        .bind(message.tenant_id.map(|tenant| tenant.0))
        .bind(&message.message_type)
        .bind(message.priority.value())
        .bind(&ciphertext)
        .bind(&recipient_hash)
        .bind(&message.subject)
        .bind(&message.text_body)
        .bind(&message.html_body)
        .bind(
            i64::try_from(message.attachment_bytes)
                .map_err(|_| StoreError::Validation("attachment size is too large".into()))?,
        )
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(row) = inserted {
            return Ok(row.try_get("id")?);
        }
        let existing: Uuid =
            sqlx::query_scalar("SELECT id FROM email_outbox WHERE idempotency_key = $1")
                .bind(&message.idempotency_key)
                .fetch_one(&mut **tx)
                .await?;
        Ok(existing)
    }

    /// Queues an email in its own transaction.
    pub async fn enqueue_email(&self, message: &NewEmailMessage) -> Result<Uuid, StoreError> {
        let mut tx = self.pool.begin().await?;
        let id = self.enqueue_email_tx(&mut tx, message).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Marks pending messages whose recipients are suppressed as blocked.
    pub async fn mark_suppressed_email_blocked(&self) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "UPDATE email_outbox o SET status = 'blocked', \
                last_error = 'recipient is suppressed after a bounce or complaint', \
                updated_at = now() \
             WHERE o.status = 'pending' AND EXISTS ( \
                SELECT 1 FROM email_suppressions s \
                WHERE s.address_hash = o.recipient_hash AND s.cleared_at IS NULL)",
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Claims the next due email within the provider rate limit.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn claim_email_outbox(
        &self,
        rate_limit_per_second: u32,
    ) -> Result<Option<ClaimedEmail>, StoreError> {
        if rate_limit_per_second == 0 {
            return Err(StoreError::Validation(
                "email rate_limit_per_second must be at least 1".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('sap.email_outbox'))")
            .execute(&mut *tx)
            .await?;
        let recent: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM email_outbox \
             WHERE last_attempt_at IS NOT NULL \
               AND last_attempt_at > now() - interval '1 second'",
        )
        .fetch_one(&mut *tx)
        .await?;
        if recent >= i64::from(rate_limit_per_second) {
            tx.commit().await?;
            return Ok(None);
        }
        let row = sqlx::query(
            "WITH next AS ( \
                 SELECT o.id FROM email_outbox o \
                 WHERE o.status = 'pending' AND o.next_attempt_at <= now() \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM email_suppressions s \
                       WHERE s.address_hash = o.recipient_hash AND s.cleared_at IS NULL) \
                 ORDER BY o.priority ASC, o.next_attempt_at ASC, o.created_at ASC, o.id ASC \
                 LIMIT 1 FOR UPDATE OF o SKIP LOCKED \
             ) \
             UPDATE email_outbox o \
             SET attempts = o.attempts + 1, last_attempt_at = now(), \
                 next_attempt_at = now() + interval '5 minutes', updated_at = now() \
             FROM next WHERE o.id = next.id \
             RETURNING o.id, o.tenant_id, o.message_type, o.priority, \
                o.recipient_ciphertext, o.subject, o.text_body, o.html_body, \
                o.attachment_bytes, o.attempts",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let claimed = ClaimedEmail {
            id: row.try_get("id")?,
            tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
            message_type: row.try_get("message_type")?,
            priority: row.try_get("priority")?,
            recipient: self
                .decrypt_email_address(&row.try_get::<String, _>("recipient_ciphertext")?)?,
            subject: row.try_get("subject")?,
            text_body: row.try_get("text_body")?,
            html_body: row.try_get("html_body")?,
            attachment_bytes: u64::try_from(row.try_get::<i64, _>("attachment_bytes")?)
                .unwrap_or(0),
            attempts: row.try_get("attempts")?,
        };
        tx.commit().await?;
        Ok(Some(claimed))
    }

    /// Claims one specific pending message by id for the test-mail command.
    #[tracing::instrument(level = "debug", skip_all, fields(email_id = %id))]
    pub async fn claim_email_outbox_by_id(
        &self,
        id: Uuid,
    ) -> Result<Option<ClaimedEmail>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "WITH next AS (                  SELECT o.id FROM email_outbox o                  WHERE o.id = $1 AND o.status = 'pending'                    AND NOT EXISTS (                        SELECT 1 FROM email_suppressions s                        WHERE s.address_hash = o.recipient_hash AND s.cleared_at IS NULL)                  FOR UPDATE OF o SKIP LOCKED              )              UPDATE email_outbox o              SET attempts = o.attempts + 1, last_attempt_at = now(),                  next_attempt_at = now() + interval '5 minutes', updated_at = now()              FROM next WHERE o.id = next.id              RETURNING o.id, o.tenant_id, o.message_type, o.priority,                 o.recipient_ciphertext, o.subject, o.text_body, o.html_body,                 o.attachment_bytes, o.attempts",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let claimed = ClaimedEmail {
            id: row.try_get("id")?,
            tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
            message_type: row.try_get("message_type")?,
            priority: row.try_get("priority")?,
            recipient: self
                .decrypt_email_address(&row.try_get::<String, _>("recipient_ciphertext")?)?,
            subject: row.try_get("subject")?,
            text_body: row.try_get("text_body")?,
            html_body: row.try_get("html_body")?,
            attachment_bytes: u64::try_from(row.try_get::<i64, _>("attachment_bytes")?)
                .unwrap_or(0),
            attempts: row.try_get("attempts")?,
        };
        tx.commit().await?;
        Ok(Some(claimed))
    }

    /// Marks a message accepted by the provider and records its admin-only cost usage.
    #[tracing::instrument(level = "debug", skip_all, fields(email_id = %id))]
    pub async fn complete_email_send(
        &self,
        id: Uuid,
        attempt: i32,
        provider: &str,
        provider_message_id: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT tenant_id, message_type FROM email_outbox WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(());
        };
        let tenant_id: Option<Uuid> = row.try_get("tenant_id")?;
        let message_type: String = row.try_get("message_type")?;
        sqlx::query(
            "UPDATE email_outbox SET status = 'sent', sent_at = now(), \
                provider_message_id = $2, last_error = NULL, updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(provider_message_id)
        .execute(&mut *tx)
        .await?;
        let mut usage = NewUsageRecord::shared_overhead(
            "email",
            sap_domain::usage_dimensions::ITEMS,
            1.0,
            UsageQuality::Measured,
        )
        .key(format!("email:{id}:attempt:{attempt}"))
        .stage(message_type, attempt.max(0))
        .destination(provider)
        .overhead(OverheadCause::Email);
        if let Some(tenant_id) = tenant_id {
            usage = usage.resource("system", tenant_id);
        }
        append_usage_tx(&mut tx, &usage).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records a failed delivery attempt and schedules retries with increasing delays.
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(level = "debug", skip_all, fields(email_id = %id))]
    pub async fn fail_email_send(
        &self,
        id: Uuid,
        attempt: i32,
        kind: EmailFailureKind,
        error: &str,
        retry_after: Option<Duration>,
    ) -> Result<(), StoreError> {
        let row = sqlx::query(
            "SELECT attempts, \
                    GREATEST(EXTRACT(EPOCH FROM \
                        (created_at + ($2 * interval '1 hour') - now()))::bigint, 0) \
                        AS remaining_seconds \
             FROM email_outbox WHERE id = $1",
        )
        .bind(id)
        .bind(EMAIL_RETRY_WINDOW_HOURS)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(());
        };
        let attempts: i32 = row.try_get("attempts")?;
        let remaining_seconds = row.try_get::<i64, _>("remaining_seconds")?.max(0);
        let permanent = kind == EmailFailureKind::Permanent;
        let failed = permanent || attempts >= MAX_EMAIL_ATTEMPTS || remaining_seconds == 0;
        let exponent = u32::try_from(attempt.saturating_sub(1).clamp(0, 12)).unwrap_or(0);
        let backoff = Duration::from_secs(30_u64.saturating_mul(1_u64 << exponent).min(21_600));
        let remaining = Duration::from_secs(u64::try_from(remaining_seconds).unwrap_or(0));
        let delay = retry_after.unwrap_or(backoff).min(remaining);
        let seconds = i64::try_from(delay.as_secs()).unwrap_or(21_600);
        let sanitized = redact_email_addresses(error);
        let sanitized: String = sanitized.chars().take(4000).collect();
        sqlx::query(
            "UPDATE email_outbox SET \
                status = CASE WHEN $2 THEN 'failed' ELSE 'pending' END, \
                last_error = $3, \
                next_attempt_at = CASE WHEN $2 THEN next_attempt_at \
                    ELSE now() + ($4 * interval '1 second') END, \
                updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(failed)
        .bind(&sanitized)
        .bind(seconds)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Marks a claimed message blocked without sending.
    pub async fn mark_email_blocked(&self, id: Uuid, reason: &str) -> Result<(), StoreError> {
        let reason = redact_email_addresses(reason);
        let reason: String = reason.chars().take(4000).collect();
        sqlx::query(
            "UPDATE email_outbox SET status = 'blocked', last_error = $2, updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(&reason)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records bounce or complaint recipients and matches the stored provider message ID.
    pub async fn record_email_provider_event(
        &self,
        kind: &str,
        provider_message_id: Option<&str>,
        addresses: &[String],
    ) -> Result<u64, StoreError> {
        if !matches!(kind, "bounce" | "complaint") {
            return Err(StoreError::Validation(
                "email provider event must be bounce or complaint".into(),
            ));
        }
        let mut hashes = Vec::with_capacity(addresses.len());
        for address in addresses {
            hashes.push(self.email_address_hash(address)?);
        }
        let mut tx = self.pool.begin().await?;
        for hash in &hashes {
            sqlx::query(
                "INSERT INTO email_suppressions \
                 (address_hash, reason, provider_message_id) VALUES ($1, $2, $3) \
                 ON CONFLICT (address_hash) DO UPDATE SET \
                    reason = EXCLUDED.reason, \
                    provider_message_id = EXCLUDED.provider_message_id, \
                    updated_at = now(), \
                    cleared_at = NULL",
            )
            .bind(hash)
            .bind(kind)
            .bind(provider_message_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE email_outbox SET status = 'blocked', \
                    last_error = 'recipient is suppressed after a bounce or complaint', \
                    updated_at = now() \
                 WHERE status = 'pending' AND recipient_hash = $1",
            )
            .bind(hash)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(message_id) = provider_message_id {
            sqlx::query(
                "UPDATE email_outbox SET provider_event = $2, provider_event_at = now(), \
                    updated_at = now() \
                 WHERE provider_message_id = $1",
            )
            .bind(message_id)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(hashes.len() as u64)
    }

    /// Returns whether an address is currently suppressed.
    pub async fn is_email_suppressed(&self, address: &str) -> Result<bool, StoreError> {
        let hash = self.email_address_hash(address)?;
        let suppressed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM email_suppressions \
             WHERE address_hash = $1 AND cleared_at IS NULL)",
        )
        .bind(hash)
        .fetch_one(&self.pool)
        .await?;
        Ok(suppressed)
    }

    /// Lists bounce and complaint suppressions without returning addresses.
    pub async fn list_email_suppressions(&self) -> Result<Vec<EmailSuppressionRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT address_hash, reason, provider_message_id, \
                to_char(created_at AT TIME ZONE 'UTC', \
                  'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
                to_char(updated_at AT TIME ZONE 'UTC', \
                  'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at, \
                CASE WHEN cleared_at IS NULL THEN NULL ELSE \
                  to_char(cleared_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS cleared_at \
             FROM email_suppressions ORDER BY updated_at DESC, address_hash LIMIT 500",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(EmailSuppressionRecord {
                    address_hash: row.try_get("address_hash")?,
                    reason: row.try_get("reason")?,
                    provider_message_id: row.try_get("provider_message_id")?,
                    created_at: row.try_get("created_at")?,
                    updated_at: row.try_get("updated_at")?,
                    cleared_at: row.try_get("cleared_at")?,
                })
            })
            .collect()
    }

    /// Clears a suppression by its stored keyed address hash.
    pub async fn clear_email_suppression(&self, address_hash: &str) -> Result<bool, StoreError> {
        if address_hash.len() != 64
            || !address_hash
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            return Err(StoreError::Validation(
                "suppression hash must be 64 hexadecimal characters".into(),
            ));
        }
        let result = sqlx::query(
            "UPDATE email_suppressions SET cleared_at = now(), updated_at = now() \
             WHERE address_hash = $1 AND cleared_at IS NULL",
        )
        .bind(address_hash.to_ascii_lowercase())
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Clears a suppression by plaintext address, returning whether one was active.
    pub async fn clear_email_suppression_for_address(
        &self,
        address: &str,
    ) -> Result<bool, StoreError> {
        let hash = self.email_address_hash(address)?;
        self.clear_email_suppression(&hash).await
    }

    /// Returns admin statistics grouped by message type and tenant ID.
    pub async fn email_delivery_stats(
        &self,
        filter: &EmailStatsFilter,
    ) -> Result<Vec<EmailStatsRow>, StoreError> {
        let tenant_id = filter.tenant_id.map(|tenant| tenant.0);
        let rows = sqlx::query(
            "SELECT message_type, tenant_id, \
                count(*)::bigint AS total, \
                count(*) FILTER (WHERE status = 'pending')::bigint AS pending, \
                count(*) FILTER (WHERE status = 'sent')::bigint AS sent, \
                count(*) FILTER (WHERE status = 'failed')::bigint AS failed, \
                count(*) FILTER (WHERE status = 'blocked')::bigint AS blocked, \
                COALESCE(SUM(attempts), 0)::bigint AS attempts, \
                count(*) FILTER (WHERE provider_event = 'bounce')::bigint AS bounced, \
                count(*) FILTER (WHERE provider_event = 'complaint')::bigint AS complained \
             FROM email_outbox \
             WHERE ($1::uuid IS NULL OR tenant_id = $1) \
               AND ($2::text IS NULL OR message_type = $2) \
               AND ($3::timestamptz IS NULL OR created_at >= $3::timestamptz) \
               AND ($4::timestamptz IS NULL OR created_at < $4::timestamptz) \
             GROUP BY message_type, tenant_id",
        )
        .bind(tenant_id)
        .bind(filter.message_type.as_deref())
        .bind(filter.after.as_deref())
        .bind(filter.before.as_deref())
        .fetch_all(&self.pool)
        .await?;
        let mut stats: BTreeMap<(String, Option<Uuid>), EmailStatsRow> = BTreeMap::new();
        for row in rows {
            let message_type: String = row.try_get("message_type")?;
            let row_tenant: Option<Uuid> = row.try_get("tenant_id")?;
            stats.insert(
                (message_type.clone(), row_tenant),
                EmailStatsRow {
                    message_type,
                    tenant_id: row_tenant,
                    total: row.try_get("total")?,
                    pending: row.try_get("pending")?,
                    sent: row.try_get("sent")?,
                    failed: row.try_get("failed")?,
                    blocked: row.try_get("blocked")?,
                    attempts: row.try_get("attempts")?,
                    bounced: row.try_get("bounced")?,
                    complained: row.try_get("complained")?,
                    cost_usd: Decimal::ZERO,
                },
            );
        }
        let cost_rows = sqlx::query(
            "SELECT stage AS message_type, resource_id AS tenant_id, \
                    COALESCE(SUM(raw_cost_usd), 0)::text AS cost_usd \
             FROM cost_records \
             WHERE category = 'email' AND operation = 'email' \
               AND entry_kind IN ('cost', 'adjustment') AND stage IS NOT NULL \
               AND ($1::uuid IS NULL OR resource_id = $1) \
               AND ($2::text IS NULL OR stage = $2) \
               AND ($3::timestamptz IS NULL OR occurred_at >= $3::timestamptz) \
               AND ($4::timestamptz IS NULL OR occurred_at < $4::timestamptz) \
             GROUP BY stage, resource_id",
        )
        .bind(tenant_id)
        .bind(filter.message_type.as_deref())
        .bind(filter.after.as_deref())
        .bind(filter.before.as_deref())
        .fetch_all(&self.pool)
        .await?;
        for row in cost_rows {
            let message_type: String = row.try_get("message_type")?;
            let row_tenant: Option<Uuid> = row.try_get("tenant_id")?;
            let cost_text: String = row.try_get("cost_usd")?;
            let cost = parse_decimal(&cost_text).map_err(|error| {
                StoreError::InvalidData(format!("invalid email cost total: {error}"))
            })?;
            stats
                .entry((message_type.clone(), row_tenant))
                .and_modify(|entry| entry.cost_usd = cost)
                .or_insert(EmailStatsRow {
                    message_type,
                    tenant_id: row_tenant,
                    total: 0,
                    pending: 0,
                    sent: 0,
                    failed: 0,
                    blocked: 0,
                    attempts: 0,
                    bounced: 0,
                    complained: 0,
                    cost_usd: cost,
                });
        }
        Ok(stats.into_values().collect())
    }

    /// Deletes outbox rows (including encrypted addresses) past retention.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn prune_email_outbox(&self, retention: Duration) -> Result<u64, StoreError> {
        if retention.is_zero() {
            return Ok(0);
        }
        let seconds = i64::try_from(retention.as_secs())
            .map_err(|_| StoreError::Validation("email retention is too long".into()))?;
        let result = sqlx::query(
            "DELETE FROM email_outbox \
             WHERE status IN ('sent', 'failed', 'blocked') \
               AND created_at < now() - ($1 * interval '1 second')",
        )
        .bind(seconds)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

fn validate_message(message: &NewEmailMessage) -> Result<(), StoreError> {
    if message.idempotency_key.trim().is_empty() || message.idempotency_key.chars().count() > 512 {
        return Err(StoreError::Validation(
            "email idempotency key must contain 1 to 512 characters".into(),
        ));
    }
    if message.message_type.trim().is_empty()
        || message.message_type.chars().count() > 128
        || message.message_type.chars().any(char::is_control)
    {
        return Err(StoreError::Validation(
            "email message type must contain 1 to 128 printable characters".into(),
        ));
    }
    if message.subject.trim().is_empty()
        || message.subject.chars().count() > 998
        || message.subject.contains(['\r', '\n'])
    {
        return Err(StoreError::Validation(
            "email subject must contain 1 to 998 characters without line breaks".into(),
        ));
    }
    if message.text_body.len() > 1_048_576
        || message
            .html_body
            .as_ref()
            .is_some_and(|body| body.len() > 1_048_576)
    {
        return Err(StoreError::Validation("email body exceeds 1 MiB".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{redact_email_addresses, resolve_encryption_key};

    const KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";

    #[test]
    fn key_sources_are_exclusive_and_email_errors_name_the_variable() {
        assert_eq!(
            resolve_encryption_key(None, None, None, |_| unreachable!(), |_| unreachable!())
                .unwrap(),
            None
        );
        assert_eq!(
            resolve_encryption_key(
                None,
                Some("/run/email-key".into()),
                None,
                |_| Ok(format!("{KEY}\n")),
                |_| unreachable!(),
            )
            .unwrap(),
            Some([0x22; 32])
        );
        let error = resolve_encryption_key(
            Some(KEY.into()),
            Some("/run/email-key".into()),
            None,
            |_| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("SAP_EMAIL_ENCRYPTION_KEY"));
    }

    #[test]
    fn errors_redact_address_like_tokens() {
        let redacted = redact_email_addresses("rejected <person@example.com> by server");
        assert_eq!(redacted, "rejected <[redacted]> by server");
        assert!(!redacted.contains("person@example.com"));
    }
}
