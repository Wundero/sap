//! SMTP backend with mandatory TLS and secret re-resolution for rotation.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use lettre::message::{Mailbox, MultiPart, SinglePart, header};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use super::{EmailBackend, EmailError, OutboundEmail, SendReceipt, SmtpConfig, SmtpTlsMode};

/// Where the SMTP password is read from at send time.
#[derive(Clone)]
pub enum SecretSource {
    /// Read an environment variable.
    Env(String),
    /// Read a mounted secret file (re-read for every send attempt).
    File(PathBuf),
    /// Run a command and use its trimmed stdout (re-run for every send attempt).
    Command(String),
}

impl std::fmt::Debug for SecretSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Env(name) => formatter
                .debug_tuple("SecretSource::Env")
                .field(name)
                .finish(),
            Self::File(path) => formatter
                .debug_tuple("SecretSource::File")
                .field(path)
                .finish(),
            Self::Command(_) => formatter
                .debug_tuple("SecretSource::Command")
                .field(&"[redacted]")
                .finish(),
        }
    }
}

impl SecretSource {
    /// Resolves the current secret value. Errors never include the secret.
    pub fn resolve(&self) -> Result<String, EmailError> {
        let value = match self {
            Self::Env(name) => std::env::var(name).map_err(|_| {
                EmailError::permanent(format!(
                    "SMTP password secret environment variable {name} is not set"
                ))
            })?,
            Self::File(path) => std::fs::read_to_string(path).map_err(|error| {
                EmailError::permanent(format!(
                    "SMTP password secret file {} could not be read: {error}",
                    path.display()
                ))
            })?,
            Self::Command(command) => {
                let output = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(command)
                    .output()
                    .map_err(|error| {
                        EmailError::permanent(format!(
                            "SMTP password secret command failed to start: {error}"
                        ))
                    })?;
                if !output.status.success() {
                    return Err(EmailError::permanent(format!(
                        "SMTP password secret command exited with {}",
                        output.status
                    )));
                }
                String::from_utf8(output.stdout).map_err(|_| {
                    EmailError::permanent("SMTP password secret command returned non-UTF-8 output")
                })?
            }
        };
        let value = value.trim_end_matches(['\r', '\n']).to_owned();
        if value.is_empty() {
            return Err(EmailError::permanent("SMTP password secret is empty"));
        }
        Ok(value)
    }
}

/// SMTP sender using TLS and credentials loaded from the configured secret source.
#[derive(Debug, Clone)]
pub struct SmtpEmailBackend {
    config: SmtpConfig,
}

impl SmtpEmailBackend {
    /// Creates a backend for the validated SMTP configuration.
    #[must_use]
    pub fn new(config: SmtpConfig) -> Self {
        Self { config }
    }

    fn transport(&self) -> Result<AsyncSmtpTransport<Tokio1Executor>, EmailError> {
        let mut tls_builder = TlsParameters::builder(self.config.host.clone());
        if let Some(path) = &self.config.ca_file {
            let pem = std::fs::read(path).map_err(|error| {
                EmailError::permanent(format!(
                    "SMTP CA file {} could not be read: {error}",
                    path.display()
                ))
            })?;
            let certificate = Certificate::from_pem(&pem).map_err(|error| {
                EmailError::permanent(format!(
                    "SMTP CA file {} is not a valid PEM certificate: {error}",
                    path.display()
                ))
            })?;
            tls_builder = tls_builder.add_root_certificate(certificate);
        }
        let tls = tls_builder.build().map_err(|error| {
            EmailError::permanent(format!("SMTP TLS configuration failed: {error}"))
        })?;
        let tls = match self.config.tls {
            SmtpTlsMode::StartTls => Tls::Required(tls),
            SmtpTlsMode::Implicit => Tls::Wrapper(tls),
        };
        let mut builder =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(self.config.host.clone())
                .port(self.config.port)
                .timeout(Some(Duration::from_secs(20)))
                .tls(tls);
        if let Some(username) = &self.config.username {
            let password = self.config.password.resolve()?;
            builder = builder.credentials(Credentials::new(username.clone(), password));
        }
        Ok(builder.build())
    }

    fn build_message(&self, message: &OutboundEmail) -> Result<Message, EmailError> {
        let from: Mailbox = message.from.parse().map_err(|error| {
            EmailError::permanent(format!("invalid SMTP sender address: {error}"))
        })?;
        let to: Mailbox = message.to.parse().map_err(|error| {
            EmailError::permanent(format!("invalid SMTP recipient address: {error}"))
        })?;
        let mut builder = Message::builder()
            .from(from)
            .to(to)
            .subject(message.subject.clone())
            .message_id(Some(message.message_id.clone()));
        if let Some(reply_to) = &message.reply_to {
            let reply_to: Mailbox = reply_to.parse().map_err(|error| {
                EmailError::permanent(format!("invalid SMTP reply-to address: {error}"))
            })?;
            builder = builder.reply_to(reply_to);
        }
        if let Some(html) = &message.html_body {
            builder
                .multipart(MultiPart::alternative_plain_html(
                    message.text_body.clone(),
                    html.clone(),
                ))
                .map_err(|error| EmailError::permanent(format!("invalid SMTP message: {error}")))
        } else {
            builder
                .singlepart(
                    SinglePart::builder()
                        .header(header::ContentType::TEXT_PLAIN)
                        .body(message.text_body.clone()),
                )
                .map_err(|error| EmailError::permanent(format!("invalid SMTP message: {error}")))
        }
    }
}

#[async_trait]
impl EmailBackend for SmtpEmailBackend {
    async fn send(&self, message: &OutboundEmail) -> Result<SendReceipt, EmailError> {
        let transport = self.transport()?;
        let email = self.build_message(message)?;
        transport.send(email).await.map_err(classify_smtp_error)?;
        Ok(SendReceipt {
            provider_message_id: message.message_id.clone(),
        })
    }

    fn name(&self) -> &'static str {
        "smtp"
    }
}

fn classify_smtp_error(error: lettre::transport::smtp::Error) -> EmailError {
    if error.is_permanent() {
        let status = error.status().map(u16::from);
        if matches!(status, Some(530 | 534 | 535)) {
            return EmailError::permanent(format!(
                "SMTP authentication failed ({}): check the SMTP username and rotated password secret",
                status.unwrap_or_default()
            ));
        }
        return EmailError::permanent(format!(
            "SMTP server permanently rejected the message: {error}"
        ));
    }
    if error.is_transient() || error.is_timeout() {
        return EmailError::temporary(format!("SMTP server temporarily failed: {error}"));
    }
    if error.is_tls() {
        return EmailError::permanent(format!(
            "SMTP TLS handshake or verification failed: {error}"
        ));
    }
    if error.is_client() || error.is_response() {
        return EmailError::permanent(format!("SMTP message was rejected: {error}"));
    }
    EmailError::temporary(format!("SMTP connection failed: {error}"))
}
