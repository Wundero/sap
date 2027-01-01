//! Tenant email contacts, verification links, preferences, unsubscribe tokens,
//! and email address rate limits.

use sap_domain::TenantId;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::email::EmailPriority;
use crate::{Store, StoreError};

/// Why a tenant stores an email contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmailContactPurpose {
    /// Billing and spend notices.
    Billing,
    /// Security and credential notices.
    Security,
    /// General tenant notices.
    General,
}

impl EmailContactPurpose {
    /// Returns the stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Billing => "billing",
            Self::Security => "security",
            Self::General => "general",
        }
    }

    /// Parses a stored value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "billing" => Some(Self::Billing),
            "security" => Some(Self::Security),
            "general" => Some(Self::General),
            _ => None,
        }
    }
}

/// Fixed email message types from the message catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmailMessageKind {
    /// Verify an email address for a new contact or sign-up.
    VerifyEmail,
    /// Invite an address to create a tenant.
    TenantInvite,
    /// Approve a sign-up request.
    SignupApproved,
    /// Reject a sign-up request.
    SignupRejected,
    /// Invite an address to a tenant team.
    TeamInvite,
    /// Optional budget threshold notice.
    BudgetAlert,
    /// Spend limit reached notice.
    SpendLimitReached,
    /// Tenant suspended notice.
    TenantSuspended,
    /// Tenant deletion notice.
    TenantDeleting,
    /// Optional credential creation notice.
    CredentialCreated,
    /// Optional credential expiry notice.
    CredentialExpiring,
    /// Optional admin notice for a waiting sign-up.
    AdminSignupWaiting,
    /// Optional admin notice for failing email delivery.
    AdminEmailFailing,
}

impl EmailMessageKind {
    /// Every message type in the catalogue.
    pub const ALL: &'static [Self] = &[
        Self::VerifyEmail,
        Self::TenantInvite,
        Self::SignupApproved,
        Self::SignupRejected,
        Self::TeamInvite,
        Self::BudgetAlert,
        Self::SpendLimitReached,
        Self::TenantSuspended,
        Self::TenantDeleting,
        Self::CredentialCreated,
        Self::CredentialExpiring,
        Self::AdminSignupWaiting,
        Self::AdminEmailFailing,
    ];

    /// Returns the stable message type used in storage and statistics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VerifyEmail => "verify_email",
            Self::TenantInvite => "tenant_invite",
            Self::SignupApproved => "signup_approved",
            Self::SignupRejected => "signup_rejected",
            Self::TeamInvite => "team_invite",
            Self::BudgetAlert => "budget_alert",
            Self::SpendLimitReached => "spend_limit_reached",
            Self::TenantSuspended => "tenant_suspended",
            Self::TenantDeleting => "tenant_deleting",
            Self::CredentialCreated => "credential_created",
            Self::CredentialExpiring => "credential_expiring",
            Self::AdminSignupWaiting => "admin_signup_waiting",
            Self::AdminEmailFailing => "admin_email_failing",
        }
    }

    /// Parses a stable message type.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|kind| kind.as_str() == value)
    }

    /// Returns the delivery priority.
    #[must_use]
    pub const fn priority(self) -> EmailPriority {
        match self {
            Self::VerifyEmail => EmailPriority::Verification,
            Self::TenantInvite
            | Self::SignupApproved
            | Self::SignupRejected
            | Self::TeamInvite
            | Self::SpendLimitReached => EmailPriority::Transactional,
            Self::TenantSuspended
            | Self::TenantDeleting
            | Self::CredentialCreated
            | Self::CredentialExpiring => EmailPriority::Security,
            Self::BudgetAlert | Self::AdminSignupWaiting | Self::AdminEmailFailing => {
                EmailPriority::Alert
            }
        }
    }

    /// Returns whether the recipient may turn this message off.
    #[must_use]
    pub const fn optional(self) -> bool {
        matches!(
            self,
            Self::BudgetAlert
                | Self::CredentialCreated
                | Self::CredentialExpiring
                | Self::AdminSignupWaiting
                | Self::AdminEmailFailing
        )
    }

    /// Returns whether a panel credential may request this message type.
    #[must_use]
    pub const fn panel_allowed(self) -> bool {
        matches!(
            self,
            Self::VerifyEmail
                | Self::TenantInvite
                | Self::SignupApproved
                | Self::SignupRejected
                | Self::TeamInvite
        )
    }

    /// Returns the contact purpose that receives this message, when any.
    #[must_use]
    pub const fn contact_purpose(self) -> Option<EmailContactPurpose> {
        match self {
            Self::BudgetAlert | Self::SpendLimitReached => Some(EmailContactPurpose::Billing),
            Self::CredentialCreated | Self::CredentialExpiring => {
                Some(EmailContactPurpose::Security)
            }
            Self::TenantSuspended | Self::TenantDeleting => Some(EmailContactPurpose::General),
            _ => None,
        }
    }

    /// Returns whether the message targets deployment admins rather than a tenant.
    #[must_use]
    pub const fn admin_message(self) -> bool {
        matches!(self, Self::AdminSignupWaiting | Self::AdminEmailFailing)
    }
}

/// A stored tenant email contact with its decrypted address.
#[derive(Debug, Clone)]
pub struct EmailContactRecord {
    /// Contact identifier.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Contact purpose.
    pub purpose: EmailContactPurpose,
    /// Normalized address.
    pub address: String,
    /// Keyed hash of the normalized address.
    pub address_hash: String,
    /// Verification timestamp in RFC 3339 UTC text.
    pub verified_at: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
    /// Last update timestamp.
    pub updated_at: String,
}

/// Result of consuming a verification token.
#[derive(Debug, Clone)]
pub struct EmailVerificationResult {
    /// Owning tenant, when present.
    pub tenant_id: Option<TenantId>,
    /// Verified contact, when the token targeted a contact.
    pub contact_id: Option<Uuid>,
    /// Sign-up request linked to this token, when present.
    pub signup_id: Option<Uuid>,
    /// `contact` or `signup`.
    pub purpose: String,
    /// Keyed hash of the verified address.
    pub address_hash: String,
}

/// Expiry and resend bounds for verification links.
#[derive(Debug, Clone, Copy)]
pub struct EmailVerificationPolicy {
    /// Link lifetime in seconds.
    pub ttl_seconds: i64,
    /// Minimum delay between resends in seconds.
    pub resend_interval_seconds: i64,
    /// Maximum links issued per contact or address in an hour.
    pub max_per_hour: i64,
}

/// Per-contact preferences for optional tenant messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmailContactPreferences {
    /// Receive optional budget alerts.
    pub budget_alert: bool,
    /// Receive optional credential-created notices.
    pub credential_created: bool,
    /// Receive optional credential-expiring notices.
    pub credential_expiring: bool,
}

impl Default for EmailContactPreferences {
    fn default() -> Self {
        Self {
            budget_alert: true,
            credential_created: true,
            credential_expiring: true,
        }
    }
}

/// Generates a high-entropy opaque token.
#[must_use]
pub fn generate_email_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Returns whether a token is a bounded opaque printable string.
#[must_use]
pub fn valid_email_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 512
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
}

/// Hashes an opaque email token for storage.
#[must_use]
pub fn hash_email_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut output = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn scope_key(tenant_id: Option<TenantId>) -> String {
    tenant_id.map_or_else(
        || "admin".to_owned(),
        |tenant| format!("tenant:{}", tenant.0),
    )
}

impl Store {
    fn contact_from_row(
        &self,
        row: &sqlx::postgres::PgRow,
    ) -> Result<EmailContactRecord, StoreError> {
        let purpose: String = row.try_get("purpose")?;
        let purpose = EmailContactPurpose::parse(&purpose).ok_or_else(|| {
            StoreError::InvalidData(format!("invalid contact purpose '{purpose}'"))
        })?;
        let ciphertext: String = row.try_get("address_ciphertext")?;
        let address = self.decrypt_email_address(&ciphertext)?;
        Ok(EmailContactRecord {
            id: row.try_get("id")?,
            tenant_id: TenantId(row.try_get("tenant_id")?),
            purpose,
            address,
            address_hash: row.try_get("address_hash")?,
            verified_at: row.try_get("verified_at")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// Creates an unverified tenant contact in an existing transaction.
    pub async fn create_email_contact_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: TenantId,
        purpose: EmailContactPurpose,
        address: &str,
    ) -> Result<EmailContactRecord, StoreError> {
        let normalized = crate::email::normalize_email_address(address)?;
        let address_hash = self.email_address_hash(&normalized)?;
        let ciphertext = self.encrypt_email_address(&normalized)?;
        let id = Uuid::now_v7();
        let row = sqlx::query(
            "INSERT INTO email_contacts \
             (id, tenant_id, purpose, address_ciphertext, address_hash) \
             VALUES ($1, $2, $3, $4, $5) \
             RETURNING id, tenant_id, purpose, address_ciphertext, address_hash, \
               CASE WHEN verified_at IS NULL THEN NULL ELSE \
                 to_char(verified_at AT TIME ZONE 'UTC', \
                   'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS verified_at, \
               to_char(created_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
               to_char(updated_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at",
        )
        .bind(id)
        .bind(tenant_id.0)
        .bind(purpose.as_str())
        .bind(&ciphertext)
        .bind(&address_hash)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| {
            crate::map_constraint_error(
                error,
                "a contact with this address and purpose already exists",
            )
        })?;
        let record = EmailContactRecord {
            id: row.try_get("id")?,
            tenant_id: TenantId(row.try_get("tenant_id")?),
            purpose,
            address: normalized,
            address_hash,
            verified_at: row.try_get("verified_at")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        };
        Ok(record)
    }

    /// Creates an unverified tenant contact in its own transaction.
    pub async fn create_email_contact(
        &self,
        tenant_id: TenantId,
        purpose: EmailContactPurpose,
        address: &str,
    ) -> Result<EmailContactRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let record = self
            .create_email_contact_tx(&mut tx, tenant_id, purpose, address)
            .await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Lists all contacts for a tenant in creation order.
    pub async fn list_email_contacts(
        &self,
        tenant_id: TenantId,
    ) -> Result<Vec<EmailContactRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, purpose, address_ciphertext, address_hash, \
               CASE WHEN verified_at IS NULL THEN NULL ELSE \
                 to_char(verified_at AT TIME ZONE 'UTC', \
                   'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS verified_at, \
               to_char(created_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
               to_char(updated_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at \
             FROM email_contacts WHERE tenant_id = $1 \
             ORDER BY created_at, id",
        )
        .bind(tenant_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(|row| self.contact_from_row(row)).collect()
    }

    /// Returns one tenant contact, when present.
    pub async fn get_email_contact(
        &self,
        tenant_id: TenantId,
        contact_id: Uuid,
    ) -> Result<Option<EmailContactRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, tenant_id, purpose, address_ciphertext, address_hash, \
               CASE WHEN verified_at IS NULL THEN NULL ELSE \
                 to_char(verified_at AT TIME ZONE 'UTC', \
                   'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS verified_at, \
               to_char(created_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
               to_char(updated_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at \
             FROM email_contacts WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id.0)
        .bind(contact_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref()
            .map(|row| self.contact_from_row(row))
            .transpose()
    }

    /// Deletes a tenant contact.
    pub async fn delete_email_contact(
        &self,
        tenant_id: TenantId,
        contact_id: Uuid,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM email_contacts WHERE tenant_id = $1 AND id = $2")
            .bind(tenant_id.0)
            .bind(contact_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Returns verified contacts for a purpose with decrypted addresses.
    pub async fn list_verified_email_contacts_for_purpose(
        &self,
        tenant_id: TenantId,
        purpose: EmailContactPurpose,
    ) -> Result<Vec<EmailContactRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, purpose, address_ciphertext, address_hash, \
               to_char(verified_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS verified_at, \
               to_char(created_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
               to_char(updated_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at \
             FROM email_contacts WHERE tenant_id = $1 AND purpose = $2 \
               AND verified_at IS NOT NULL \
             ORDER BY created_at, id",
        )
        .bind(tenant_id.0)
        .bind(purpose.as_str())
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(|row| self.contact_from_row(row)).collect()
    }

    /// Returns verified contacts for a purpose within an existing transaction.
    pub async fn list_verified_email_contacts_for_purpose_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: TenantId,
        purpose: EmailContactPurpose,
    ) -> Result<Vec<EmailContactRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, purpose, address_ciphertext, address_hash, \
               to_char(verified_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS verified_at, \
               to_char(created_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
               to_char(updated_at AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at \
             FROM email_contacts WHERE tenant_id = $1 AND purpose = $2 \
               AND verified_at IS NOT NULL \
             ORDER BY created_at, id",
        )
        .bind(tenant_id.0)
        .bind(purpose.as_str())
        .fetch_all(&mut **tx)
        .await?;
        rows.iter().map(|row| self.contact_from_row(row)).collect()
    }

    /// Returns whether an optional message is enabled within an existing transaction.
    pub async fn email_preference_enabled_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: Option<TenantId>,
        address_hash: &str,
        kind: EmailMessageKind,
    ) -> Result<bool, StoreError> {
        if !kind.optional() {
            return Ok(true);
        }
        let enabled: Option<bool> = sqlx::query_scalar(
            "SELECT enabled FROM email_message_preferences \
             WHERE scope_key = $1 AND address_hash = $2 AND message_type = $3",
        )
        .bind(scope_key(tenant_id))
        .bind(address_hash)
        .bind(kind.as_str())
        .fetch_optional(&mut **tx)
        .await?;
        Ok(enabled.unwrap_or(true))
    }

    /// Returns whether an address hash is actively suppressed within a transaction.
    pub async fn email_hash_is_suppressed_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        address_hash: &str,
    ) -> Result<bool, StoreError> {
        let suppressed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM email_suppressions \
             WHERE address_hash = $1 AND cleared_at IS NULL)",
        )
        .bind(address_hash)
        .fetch_one(&mut **tx)
        .await?;
        Ok(suppressed)
    }

    /// Returns whether an address exists as an unverified tenant contact and has
    /// no verified contact for the same tenant.
    pub async fn email_address_is_unverified_contact(
        &self,
        tenant_id: TenantId,
        address_hash: &str,
    ) -> Result<bool, StoreError> {
        let unverified: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM email_contacts \
             WHERE tenant_id = $1 AND address_hash = $2 AND verified_at IS NULL)",
        )
        .bind(tenant_id.0)
        .bind(address_hash)
        .fetch_one(&self.pool)
        .await?;
        if !unverified {
            return Ok(false);
        }
        let verified: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM email_contacts \
             WHERE tenant_id = $1 AND address_hash = $2 AND verified_at IS NOT NULL)",
        )
        .bind(tenant_id.0)
        .bind(address_hash)
        .fetch_one(&self.pool)
        .await?;
        Ok(!verified)
    }

    /// Returns an unverified contact id for an address, when one exists.
    pub async fn unverified_contact_id(
        &self,
        tenant_id: TenantId,
        address_hash: &str,
    ) -> Result<Option<Uuid>, StoreError> {
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM email_contacts \
             WHERE tenant_id = $1 AND address_hash = $2 AND verified_at IS NULL \
             ORDER BY created_at, id LIMIT 1",
        )
        .bind(tenant_id.0)
        .bind(address_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(id)
    }

    /// Issues a hashed verification token in an existing transaction.
    ///
    /// Returns `None` when the resend interval or hourly cap would be exceeded.
    #[allow(clippy::too_many_arguments)]
    pub async fn issue_email_verification_token_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: Option<TenantId>,
        contact_id: Option<Uuid>,
        purpose: &str,
        address_hash: &str,
        token: Option<&str>,
        policy: EmailVerificationPolicy,
        enforce_resend: bool,
    ) -> Result<Option<String>, StoreError> {
        self.issue_verification_token_tx(
            tx,
            tenant_id,
            contact_id,
            None,
            purpose,
            address_hash,
            token,
            policy,
            enforce_resend,
        )
        .await
    }

    /// Issues a hashed verification token linked to a sign-up request.
    #[allow(clippy::too_many_arguments)]
    pub async fn issue_signup_verification_token_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        signup_id: Uuid,
        address_hash: &str,
        policy: EmailVerificationPolicy,
        enforce_resend: bool,
    ) -> Result<Option<String>, StoreError> {
        self.issue_verification_token_tx(
            tx,
            None,
            None,
            Some(signup_id),
            "signup",
            address_hash,
            None,
            policy,
            enforce_resend,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn issue_verification_token_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: Option<TenantId>,
        contact_id: Option<Uuid>,
        signup_id: Option<Uuid>,
        purpose: &str,
        address_hash: &str,
        token: Option<&str>,
        policy: EmailVerificationPolicy,
        enforce_resend: bool,
    ) -> Result<Option<String>, StoreError> {
        if !matches!(purpose, "contact" | "signup") {
            return Err(StoreError::Validation(
                "verification purpose must be contact or signup".into(),
            ));
        }
        if policy.ttl_seconds <= 0 {
            return Err(StoreError::Validation(
                "verification link lifetime must be positive".into(),
            ));
        }
        if enforce_resend {
            let row = sqlx::query(
                "SELECT \
                   COALESCE((SELECT count(*) FROM email_verification_tokens \
                     WHERE contact_id IS NOT DISTINCT FROM $2 \
                       AND tenant_id IS NOT DISTINCT FROM $1 \
                       AND address_hash = $3 \
                       AND created_at > now() - interval '1 hour'), 0)::bigint AS recent, \
                   COALESCE((SELECT GREATEST(EXTRACT(EPOCH FROM \
                     (now() - max(created_at)))::bigint, 0) \
                     FROM email_verification_tokens \
                     WHERE contact_id IS NOT DISTINCT FROM $2 \
                       AND tenant_id IS NOT DISTINCT FROM $1 \
                       AND address_hash = $3), 2147483647) AS age",
            )
            .bind(tenant_id.map(|tenant| tenant.0))
            .bind(contact_id)
            .bind(address_hash)
            .fetch_one(&mut **tx)
            .await?;
            let recent: i64 = row.try_get("recent")?;
            let age: i64 = row.try_get("age")?;
            if recent >= policy.max_per_hour.max(1)
                || (policy.resend_interval_seconds > 0 && age < policy.resend_interval_seconds)
            {
                return Ok(None);
            }
        }
        let raw_token = match token {
            Some(token) => {
                if !valid_email_token(token) {
                    return Err(StoreError::Validation("invalid email token".into()));
                }
                token.to_owned()
            }
            None => generate_email_token(),
        };
        let token_hash = hash_email_token(&raw_token);
        sqlx::query(
            "INSERT INTO email_verification_tokens \
             (id, tenant_id, contact_id, signup_id, purpose, address_hash, token_hash, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, now() + ($8 * interval '1 second'))",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id.map(|tenant| tenant.0))
        .bind(contact_id)
        .bind(signup_id)
        .bind(purpose)
        .bind(address_hash)
        .bind(&token_hash)
        .bind(policy.ttl_seconds)
        .execute(&mut **tx)
        .await
        .map_err(|error| crate::map_constraint_error(error, "verification token already exists"))?;
        Ok(Some(raw_token))
    }

    /// Consumes a single-use verification token and verifies its contact.
    pub async fn confirm_email_verification(
        &self,
        token: &str,
    ) -> Result<Option<EmailVerificationResult>, StoreError> {
        if !valid_email_token(token) {
            return Ok(None);
        }
        let token_hash = hash_email_token(token);
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT id, tenant_id, contact_id, signup_id, purpose, address_hash \
             FROM email_verification_tokens \
             WHERE token_hash = $1 AND consumed_at IS NULL AND expires_at > now() \
             FOR UPDATE",
        )
        .bind(&token_hash)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let id: Uuid = row.try_get("id")?;
        let tenant_id: Option<Uuid> = row.try_get("tenant_id")?;
        let contact_id: Option<Uuid> = row.try_get("contact_id")?;
        let signup_id: Option<Uuid> = row.try_get("signup_id")?;
        let purpose: String = row.try_get("purpose")?;
        let address_hash: String = row.try_get("address_hash")?;
        sqlx::query("UPDATE email_verification_tokens SET consumed_at = now() WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if let Some(contact_id) = contact_id {
            let verified = sqlx::query(
                "UPDATE email_contacts SET verified_at = COALESCE(verified_at, now()), \
                    updated_at = now() \
                 WHERE id = $1 AND tenant_id IS NOT DISTINCT FROM $2 \
                 RETURNING id",
            )
            .bind(contact_id)
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            if verified.is_some() {
                sqlx::query(
                    "UPDATE email_verification_tokens SET consumed_at = now() \
                     WHERE contact_id = $1 AND consumed_at IS NULL",
                )
                .bind(contact_id)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(Some(EmailVerificationResult {
            tenant_id: tenant_id.map(TenantId),
            contact_id,
            signup_id,
            purpose,
            address_hash,
        }))
    }

    /// Returns whether an optional message is enabled (default true).
    pub async fn email_preference_enabled(
        &self,
        tenant_id: Option<TenantId>,
        address_hash: &str,
        kind: EmailMessageKind,
    ) -> Result<bool, StoreError> {
        if !kind.optional() {
            return Ok(true);
        }
        let enabled: Option<bool> = sqlx::query_scalar(
            "SELECT enabled FROM email_message_preferences \
             WHERE scope_key = $1 AND address_hash = $2 AND message_type = $3",
        )
        .bind(scope_key(tenant_id))
        .bind(address_hash)
        .bind(kind.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(enabled.unwrap_or(true))
    }

    /// Returns optional preferences for one tenant contact.
    pub async fn contact_email_preferences(
        &self,
        tenant_id: TenantId,
        contact_id: Uuid,
    ) -> Result<Option<EmailContactPreferences>, StoreError> {
        let Some(contact) = self.get_email_contact(tenant_id, contact_id).await? else {
            return Ok(None);
        };
        let rows = sqlx::query(
            "SELECT message_type, enabled FROM email_message_preferences \
             WHERE scope_key = $1 AND address_hash = $2",
        )
        .bind(scope_key(Some(tenant_id)))
        .bind(&contact.address_hash)
        .fetch_all(&self.pool)
        .await?;
        let mut preferences = EmailContactPreferences::default();
        for row in rows {
            let message_type: String = row.try_get("message_type")?;
            let enabled: bool = row.try_get("enabled")?;
            match message_type.as_str() {
                "budget_alert" => preferences.budget_alert = enabled,
                "credential_created" => preferences.credential_created = enabled,
                "credential_expiring" => preferences.credential_expiring = enabled,
                _ => {}
            }
        }
        Ok(Some(preferences))
    }

    /// Sets one optional preference for a tenant contact.
    pub async fn set_contact_email_preference(
        &self,
        tenant_id: TenantId,
        contact_id: Uuid,
        kind: EmailMessageKind,
        enabled: bool,
    ) -> Result<bool, StoreError> {
        if !matches!(
            kind,
            EmailMessageKind::BudgetAlert
                | EmailMessageKind::CredentialCreated
                | EmailMessageKind::CredentialExpiring
        ) {
            return Err(StoreError::Validation(
                "preference is not supported for a tenant contact".into(),
            ));
        }
        let Some(contact) = self.get_email_contact(tenant_id, contact_id).await? else {
            return Ok(false);
        };
        self.upsert_email_preference(Some(tenant_id), &contact.address_hash, kind, enabled)
            .await?;
        Ok(true)
    }

    async fn upsert_email_preference(
        &self,
        tenant_id: Option<TenantId>,
        address_hash: &str,
        kind: EmailMessageKind,
        enabled: bool,
    ) -> Result<(), StoreError> {
        if !kind.optional() {
            return Err(StoreError::Validation(
                "message type cannot be turned off".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO email_message_preferences \
             (id, tenant_id, scope_key, address_hash, message_type, enabled) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (scope_key, address_hash, message_type) DO UPDATE SET \
               enabled = EXCLUDED.enabled, updated_at = now()",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id.map(|tenant| tenant.0))
        .bind(scope_key(tenant_id))
        .bind(address_hash)
        .bind(kind.as_str())
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Creates a hashed unsubscribe token in an existing transaction.
    pub async fn create_unsubscribe_token_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: Option<TenantId>,
        address_hash: &str,
        kind: EmailMessageKind,
    ) -> Result<String, StoreError> {
        if !kind.optional() {
            return Err(StoreError::Validation(
                "message type cannot be unsubscribed".into(),
            ));
        }
        let raw_token = generate_email_token();
        let token_hash = hash_email_token(&raw_token);
        sqlx::query(
            "INSERT INTO email_unsubscribe_tokens \
             (token_hash, tenant_id, scope_key, address_hash, message_type) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&token_hash)
        .bind(tenant_id.map(|tenant| tenant.0))
        .bind(scope_key(tenant_id))
        .bind(address_hash)
        .bind(kind.as_str())
        .execute(&mut **tx)
        .await?;
        Ok(raw_token)
    }

    /// Applies an unsubscribe token by disabling its message preference.
    pub async fn apply_email_unsubscribe(&self, token: &str) -> Result<bool, StoreError> {
        if !valid_email_token(token) {
            return Ok(false);
        }
        let token_hash = hash_email_token(token);
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT tenant_id, scope_key, address_hash, message_type \
             FROM email_unsubscribe_tokens WHERE token_hash = $1",
        )
        .bind(&token_hash)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let tenant_id: Option<Uuid> = row.try_get("tenant_id")?;
        let scope_key: String = row.try_get("scope_key")?;
        let address_hash: String = row.try_get("address_hash")?;
        let message_type: String = row.try_get("message_type")?;
        sqlx::query(
            "INSERT INTO email_message_preferences \
             (id, tenant_id, scope_key, address_hash, message_type, enabled) \
             VALUES ($1, $2, $3, $4, $5, false) \
             ON CONFLICT (scope_key, address_hash, message_type) DO UPDATE SET \
               enabled = false, updated_at = now()",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(scope_key)
        .bind(address_hash)
        .bind(message_type)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Consumes one fixed-hour unit for a recipient address.
    pub async fn consume_email_address_rate_limit_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        address_hash: &str,
        limit: i64,
    ) -> Result<bool, StoreError> {
        if limit <= 0 {
            return Ok(false);
        }
        let used: i64 = sqlx::query_scalar(
            "INSERT INTO email_address_rate_limits (address_hash, window_start, used) \
             VALUES ($1, date_trunc('hour', now()), 1) \
             ON CONFLICT (address_hash, window_start) DO UPDATE SET \
               used = email_address_rate_limits.used + 1 \
             RETURNING used",
        )
        .bind(address_hash)
        .fetch_one(&mut **tx)
        .await?;
        Ok(used <= limit)
    }

    /// Consumes one fixed-hour unit for a tenant's panel sends.
    pub async fn consume_email_tenant_rate_limit_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: TenantId,
        limit: i64,
    ) -> Result<bool, StoreError> {
        if limit <= 0 {
            return Ok(false);
        }
        let scope_id = tenant_id.0.to_string();
        let used: i64 = sqlx::query_scalar(
            "INSERT INTO rate_limit_counters \
             (tenant_id, scope_kind, scope_id, dimension, window_start, used) \
             VALUES ($1, 'tenant', $2, 'email_messages_hour', date_trunc('hour', now()), 1) \
             ON CONFLICT (tenant_id, scope_kind, scope_id, dimension, window_start) \
             DO UPDATE SET used = rate_limit_counters.used + 1 \
             RETURNING used",
        )
        .bind(tenant_id.0)
        .bind(&scope_id)
        .fetch_one(&mut **tx)
        .await?;
        Ok(used <= limit)
    }
}
