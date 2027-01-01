//! Email delivery backends, durable outbox worker, SES notification verification,
//! and admin/test entry points.

pub mod catalog;
mod notification;
mod ses;
mod smtp;
mod sns;

pub(crate) use notification::ses_notifications;

pub use catalog::{EmailBranding, EmailMessagesConfig};
pub use ses::SesEmailBackend;
pub use smtp::{SecretSource, SmtpEmailBackend};
pub use sns::{SnsHttp, SnsMessage, SnsMessageKind, SnsVerifier};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::config::Config;
use crate::shutdown::{Shutdown, wait_for_drain};
use async_trait::async_trait;
use sap_store::{
    ClaimedEmail, EmailFailureKind, NewEmailMessage, Store, StoreError, redact_email_addresses,
};

/// Explicitly selected email backend configuration.
#[derive(Debug, Clone)]
pub enum EmailBackendConfig {
    /// Amazon SES v2 using the standard AWS credential chain.
    Ses(SesConfig),
    /// SMTP with mandatory TLS.
    Smtp(SmtpConfig),
}

/// SES v2 delivery settings.
#[derive(Debug, Clone)]
pub struct SesConfig {
    /// AWS region for SES v2.
    pub region: String,
    /// SES configuration set applied to sends for event publishing.
    pub configuration_set: Option<String>,
    /// SNS topic ARN allowed to deliver bounce/complaint notifications.
    pub notification_topic_arn: Option<String>,
}

/// Required SMTP transport security mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpTlsMode {
    /// Upgrade the SMTP connection with STARTTLS before authentication or sending.
    StartTls,
    /// Use implicit TLS from the start of the connection.
    Implicit,
}

/// SMTP delivery settings.
#[derive(Debug, Clone)]
pub struct SmtpConfig {
    /// SMTP server hostname.
    pub host: String,
    /// SMTP server port.
    pub port: u16,
    /// Required TLS mode.
    pub tls: SmtpTlsMode,
    /// Optional SMTP username; authentication is disabled when omitted.
    pub username: Option<String>,
    /// Secret source for the SMTP password, resolved for each send attempt.
    pub password: SecretSource,
    /// Optional custom CA certificate PEM for a private SMTP server.
    pub ca_file: Option<PathBuf>,
}

/// Complete enabled email configuration.
#[derive(Debug, Clone)]
pub struct EmailConfig {
    /// Explicit backend selection; there is no automatic fallback.
    pub backend: EmailBackendConfig,
    /// Sender address used for every message.
    pub from_address: String,
    /// Optional Reply-To address.
    pub reply_to_address: Option<String>,
    /// Maximum send attempts started per second across workers.
    pub rate_limit_per_second: u32,
    /// Terminal outbox row retention in seconds; zero disables pruning.
    pub retention_seconds: u64,
    /// Fixed message catalogue, deployment branding, links, and send limits.
    pub messages: EmailMessagesConfig,
}

impl EmailConfig {
    /// Returns the configured backend name for statistics and logs.
    #[must_use]
    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            EmailBackendConfig::Ses(_) => "ses",
            EmailBackendConfig::Smtp(_) => "smtp",
        }
    }
}

/// A message to deliver through the selected backend.
#[derive(Clone)]
pub struct OutboundEmail {
    /// Sender address.
    pub from: String,
    /// Optional Reply-To address.
    pub reply_to: Option<String>,
    /// Recipient address.
    pub to: String,
    /// Subject line.
    pub subject: String,
    /// Plain-text body.
    pub text_body: String,
    /// Optional HTML body.
    pub html_body: Option<String>,
    /// Stable Message-ID header for SMTP and correlation.
    pub message_id: String,
    /// Attachment bytes counted for cost pricing.
    pub attachment_bytes: u64,
}

impl std::fmt::Debug for OutboundEmail {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OutboundEmail")
            .field("from", &self.from)
            .field("reply_to", &self.reply_to)
            .field("to", &"[redacted]")
            .field("subject", &"[redacted]")
            .field("message_id", &self.message_id)
            .field("attachment_bytes", &self.attachment_bytes)
            .finish()
    }
}

/// Provider acceptance receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendReceipt {
    /// Provider message ID (SES MessageId or SMTP generated Message-ID).
    pub provider_message_id: String,
}

/// Whether delivery errors are temporary or permanent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailErrorKind {
    /// Retry later.
    Temporary,
    /// Stop retrying.
    Permanent,
}

/// Classified email delivery error with no recipient addresses in its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailError {
    /// Retryability classification.
    pub kind: EmailErrorKind,
    /// Sanitized operator-facing error message.
    pub message: String,
    /// Optional provider-requested retry delay.
    pub retry_after: Option<Duration>,
}

impl EmailError {
    /// Creates a temporary error with address-like tokens removed.
    #[must_use]
    pub fn temporary(message: impl Into<String>) -> Self {
        Self {
            kind: EmailErrorKind::Temporary,
            message: redact_email_addresses(&message.into()),
            retry_after: None,
        }
    }

    /// Creates a permanent error with address-like tokens removed.
    #[must_use]
    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            kind: EmailErrorKind::Permanent,
            message: redact_email_addresses(&message.into()),
            retry_after: None,
        }
    }

    /// Sets a provider retry delay.
    #[must_use]
    pub fn with_retry_after(mut self, retry_after: Option<Duration>) -> Self {
        self.retry_after = retry_after;
        self
    }
}

impl std::fmt::Display for EmailError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EmailError {}

/// One delivery backend. Selection is explicit and never falls back to another backend.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait EmailBackend: Send + Sync {
    /// Sends one message and returns the provider message ID on acceptance.
    async fn send(&self, message: &OutboundEmail) -> Result<SendReceipt, EmailError>;
    /// Backend name recorded in outbox attempts and usage records.
    fn name(&self) -> &'static str;
}

/// Process email runtime shared by API notifications and the outbox worker.
#[derive(Clone)]
pub struct EmailRuntime {
    /// Active configuration.
    pub config: EmailConfig,
    backend: Arc<dyn EmailBackend>,
    sns: Option<SnsVerifier>,
}

impl std::fmt::Debug for EmailRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EmailRuntime")
            .field("backend", &self.config.backend_name())
            .field("rate_limit_per_second", &self.config.rate_limit_per_second)
            .field("has_sns", &self.sns.is_some())
            .finish()
    }
}

impl EmailRuntime {
    /// Builds the runtime from validated configuration.
    pub async fn build(config: EmailConfig) -> Result<Self, EmailError> {
        let (backend, sns): (Arc<dyn EmailBackend>, Option<SnsVerifier>) = match &config.backend {
            EmailBackendConfig::Ses(ses) => {
                let backend = Arc::new(SesEmailBackend::from_config(ses).await?);
                let sns = ses
                    .notification_topic_arn
                    .as_ref()
                    .map(|topic| SnsVerifier::new(topic.clone()));
                (backend, sns)
            }
            EmailBackendConfig::Smtp(smtp) => (Arc::new(SmtpEmailBackend::new(smtp.clone())), None),
        };
        Ok(Self {
            config,
            backend,
            sns,
        })
    }

    /// Builds a runtime with an explicit backend (test and local seam).
    #[must_use]
    pub fn with_backend(
        config: EmailConfig,
        backend: Arc<dyn EmailBackend>,
        sns: Option<SnsVerifier>,
    ) -> Self {
        Self {
            config,
            backend,
            sns,
        }
    }

    /// Returns the active backend.
    #[must_use]
    pub fn backend(&self) -> &Arc<dyn EmailBackend> {
        &self.backend
    }

    /// Returns the SNS verifier when SES notifications are configured.
    #[must_use]
    pub fn sns(&self) -> Option<&SnsVerifier> {
        self.sns.as_ref()
    }
}

/// Builds the runtime when email is configured; returns `None` when email is off.
pub async fn build_runtime(config: &Config) -> Result<Option<Arc<EmailRuntime>>, EmailError> {
    match &config.email {
        Some(email) => {
            let key = sap_store::email_encryption_key_from_environment()
                .map_err(|error| EmailError::permanent(error.to_string()))?;
            if key.is_none() {
                return Err(EmailError::permanent(
                    "SAP_EMAIL_ENCRYPTION_KEY is required when email is enabled",
                ));
            }
            Ok(Some(Arc::new(EmailRuntime::build(email.clone()).await?)))
        }
        None => Ok(None),
    }
}

fn outbound_from_claimed(config: &EmailConfig, claimed: &ClaimedEmail) -> OutboundEmail {
    let domain = config
        .from_address
        .rsplit_once('@')
        .map_or("sap.local", |(_, domain)| domain);
    OutboundEmail {
        from: config.from_address.clone(),
        reply_to: config.reply_to_address.clone(),
        to: claimed.recipient.clone(),
        subject: claimed.subject.clone(),
        text_body: claimed.text_body.clone(),
        html_body: claimed.html_body.clone(),
        message_id: format!("<{}.{}@{domain}>", claimed.id, claimed.attempts),
        attachment_bytes: claimed.attachment_bytes,
    }
}

/// Delivers one already-claimed outbox row and records its outcome.
pub async fn deliver_claimed(
    store: &Store,
    runtime: &EmailRuntime,
    claimed: &ClaimedEmail,
) -> Result<SendReceipt, EmailError> {
    let message = outbound_from_claimed(&runtime.config, claimed);
    match runtime.backend.send(&message).await {
        Ok(receipt) => {
            if let Err(error) = store
                .complete_email_send(
                    claimed.id,
                    claimed.attempts,
                    runtime.backend.name(),
                    &receipt.provider_message_id,
                )
                .await
            {
                tracing::error!(%error, email_id = %claimed.id, "failed to record accepted email");
                return Err(
                    EmailError::temporary("failed to persist accepted email delivery")
                        .with_retry_after(Some(Duration::from_secs(300))),
                );
            }
            Ok(receipt)
        }
        Err(error) => {
            let kind = match error.kind {
                EmailErrorKind::Temporary => EmailFailureKind::Temporary,
                EmailErrorKind::Permanent => EmailFailureKind::Permanent,
            };
            if let Err(store_error) = store
                .fail_email_send(
                    claimed.id,
                    claimed.attempts,
                    kind,
                    &error.message,
                    error.retry_after,
                )
                .await
            {
                tracing::error!(%store_error, email_id = %claimed.id, "failed to record email failure");
            } else if error.kind == EmailErrorKind::Permanent {
                tracing::warn!(
                    email_id = %claimed.id,
                    message_type = %claimed.message_type,
                    error = %error.message,
                    "email delivery permanently failed"
                );
            } else {
                tracing::warn!(
                    email_id = %claimed.id,
                    message_type = %claimed.message_type,
                    error = %error.message,
                    "email delivery temporarily failed"
                );
            }
            Err(error)
        }
    }
}

/// Processes at most one pending outbox message.
#[tracing::instrument(level = "debug", skip_all)]
pub async fn process_once(store: &Store, runtime: &EmailRuntime) -> Result<bool, StoreError> {
    store.mark_suppressed_email_blocked().await?;
    let Some(claimed) = store
        .claim_email_outbox(runtime.config.rate_limit_per_second)
        .await?
    else {
        return Ok(false);
    };
    let _ = deliver_claimed(store, runtime, &claimed).await;
    Ok(true)
}

/// Runs the outbox worker until shutdown drains.
pub async fn run_worker(store: Store, runtime: Arc<EmailRuntime>, shutdown: Shutdown) {
    let mut drain = shutdown.subscribe();
    loop {
        if drain.borrow().is_some() {
            return;
        }
        let worked = match process_once(&store, &runtime).await {
            Ok(worked) => worked,
            Err(error) => {
                tracing::warn!(%error, "email outbox claim failed");
                false
            }
        };
        if !worked {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
                () = wait_for_drain(&mut drain) => return,
            }
        }
    }
}

/// Result of the `sap email test` command.
#[derive(Debug, Clone)]
pub struct TestEmailResult {
    /// Outbox row identifier.
    pub id: uuid::Uuid,
    /// Provider message ID on acceptance.
    pub provider_message_id: String,
}

/// Queues and immediately attempts one test message.
pub async fn send_test_email(
    store: &Store,
    runtime: &EmailRuntime,
    to: &str,
    tenant_id: Option<sap_domain::TenantId>,
) -> Result<TestEmailResult, String> {
    let message = NewEmailMessage {
        idempotency_key: format!("email-test:{}", uuid::Uuid::now_v7()),
        tenant_id,
        message_type: "test".into(),
        priority: sap_store::EmailPriority::Verification,
        recipient: to.to_owned(),
        subject: "SAP test email".into(),
        text_body: "This is a test message from SAP email delivery.".into(),
        html_body: Some("<p>This is a test message from SAP email delivery.</p>".into()),
        attachment_bytes: 0,
    };
    let id = store
        .enqueue_email(&message)
        .await
        .map_err(|error| error.to_string())?;
    let Some(claimed) = store
        .claim_email_outbox_by_id(id)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Err("test email was not claimable".into());
    };
    match deliver_claimed(store, runtime, &claimed).await {
        Ok(receipt) => Ok(TestEmailResult {
            id,
            provider_message_id: receipt.provider_message_id,
        }),
        Err(error) => Err(format!("test email failed: {error}")),
    }
}
