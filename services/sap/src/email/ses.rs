//! Amazon SES v2 backend using the standard AWS SDK credential chain.

use async_trait::async_trait;
use aws_config::BehaviorVersion;
use aws_config::retry::RetryConfig;
use aws_sdk_sesv2::Client;
use aws_sdk_sesv2::config::Region;
use aws_sdk_sesv2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_sesv2::operation::send_email::SendEmailError;
use aws_sdk_sesv2::types::{Body, Content, Destination, EmailContent, Message};

use super::{EmailBackend, EmailError, OutboundEmail, SendReceipt, SesConfig};

/// SES v2 sender. Credentials and rotation are handled by the AWS SDK default chain.
#[derive(Clone)]
pub struct SesEmailBackend {
    client: Client,
    configuration_set: Option<String>,
}

impl std::fmt::Debug for SesEmailBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SesEmailBackend")
            .field("configuration_set", &self.configuration_set)
            .finish()
    }
}

impl SesEmailBackend {
    /// Builds an SES client from the standard AWS SDK credential chain.
    ///
    /// No access keys are stored or read from SAP configuration. The chain covers
    /// ECS task roles, EKS Pod Identity/IRSA workload identity, EC2 instance roles,
    /// environment credentials, and local AWS profiles.
    pub async fn from_config(config: &SesConfig) -> Result<Self, EmailError> {
        if config.region.trim().is_empty() {
            return Err(EmailError::permanent(
                "SES backend requires email.ses.region or SAP_SES_REGION/AWS_REGION",
            ));
        }
        let sdk_config = aws_config::defaults(BehaviorVersion::latest())
            .region(Region::new(config.region.trim().to_owned()))
            .retry_config(RetryConfig::disabled())
            .load()
            .await;
        Ok(Self {
            client: Client::new(&sdk_config),
            configuration_set: config.configuration_set.clone(),
        })
    }

    /// Builds a backend around an explicitly constructed SDK client (test seam).
    #[doc(hidden)]
    #[must_use]
    pub fn from_client(client: Client, configuration_set: Option<String>) -> Self {
        Self {
            client,
            configuration_set,
        }
    }
}

#[async_trait]
impl EmailBackend for SesEmailBackend {
    async fn send(&self, message: &OutboundEmail) -> Result<SendReceipt, EmailError> {
        let subject = Content::builder()
            .data(message.subject.clone())
            .charset("UTF-8")
            .build()
            .map_err(|error| EmailError::permanent(format!("invalid SES subject: {error}")))?;
        let text = Content::builder()
            .data(message.text_body.clone())
            .charset("UTF-8")
            .build()
            .map_err(|error| EmailError::permanent(format!("invalid SES body: {error}")))?;
        let mut body = Body::builder().text(text);
        if let Some(html) = &message.html_body {
            let html = Content::builder()
                .data(html.clone())
                .charset("UTF-8")
                .build()
                .map_err(|error| {
                    EmailError::permanent(format!("invalid SES HTML body: {error}"))
                })?;
            body = body.html(html);
        }
        let content = Message::builder()
            .subject(subject)
            .body(body.build())
            .build();
        let destination = Destination::builder()
            .to_addresses(message.to.clone())
            .build();
        let email_content = EmailContent::builder().simple(content).build();
        let mut request = self
            .client
            .send_email()
            .from_email_address(message.from.clone())
            .destination(destination)
            .content(email_content);
        if let Some(reply_to) = &message.reply_to {
            request = request.reply_to_addresses(reply_to.clone());
        }
        if let Some(configuration_set) = &self.configuration_set {
            request = request.configuration_set_name(configuration_set.clone());
        }
        let output = request.send().await.map_err(classify_ses_error)?;
        let message_id = output.message_id().ok_or_else(|| {
            EmailError::temporary("Amazon SES accepted the message without returning a MessageId")
        })?;
        Ok(SendReceipt {
            provider_message_id: message_id.to_owned(),
        })
    }

    fn name(&self) -> &'static str {
        "ses"
    }
}

fn classify_ses_error(error: SdkError<SendEmailError>) -> EmailError {
    match error {
        SdkError::ServiceError(context) => {
            let status = context.raw().status().as_u16();
            classify_service_error(context.err(), status)
        }
        other => {
            let text = other.to_string();
            let lower = text.to_ascii_lowercase();
            if lower.contains("credential")
                && (lower.contains("not found")
                    || lower.contains("no credentials")
                    || lower.contains("failed to load")
                    || lower.contains("could not"))
            {
                EmailError::temporary(format!(
                    "AWS credentials unavailable for SES ({text}); use an ECS task role, EKS workload identity, EC2 instance role, or local AWS profile"
                ))
            } else {
                EmailError::temporary(format!("SES request failed: {text}"))
            }
        }
    }
}

fn classify_service_error(error: &SendEmailError, status: u16) -> EmailError {
    let code = error.code().unwrap_or("UnknownError");
    let message = error.message().unwrap_or("");
    let is = |value: &str| code.eq_ignore_ascii_case(value);
    if is("AccessDeniedException")
        || is("AccessDenied")
        || code.to_ascii_lowercase().contains("accessdenied")
    {
        return EmailError::permanent(format!(
            "Amazon SES denied ses:SendEmail ({code}). The worker role needs ses:SendEmail on the sending identity and configuration set with the ses:FromAddress condition; see docs/email.md"
        ));
    }
    if is("AccountSuspendedException") {
        return EmailError::permanent(
            "Amazon SES account sending is suspended; resolve the SES account restriction and clear suppressions after verifying",
        );
    }
    if is("SendingPausedException") || is("ConfigurationSetSendingPausedException") {
        return EmailError::permanent(format!(
            "Amazon SES sending is paused ({code}); resume sending for the account or configuration set"
        ));
    }
    if is("MessageRejected") {
        return EmailError::permanent(format!(
            "Amazon SES rejected the message (MessageRejected): {message}"
        ));
    }
    if is("MailFromDomainNotVerifiedException") {
        return EmailError::permanent(
            "Amazon SES mail-from domain is not verified; verify the domain or MAIL FROM in SES",
        );
    }
    if is("ConfigurationSetDoesNotExistException") {
        return EmailError::permanent(
            "Amazon SES configuration set does not exist in this region; check email.ses.configuration_set",
        );
    }
    if is("NotFoundException") || is("BadRequestException") || is("ValidationException") {
        return EmailError::permanent(format!(
            "Amazon SES rejected the request ({code}): {message}"
        ));
    }
    if is("TooManyRequestsException") || is("LimitExceededException") || is("Throttling") {
        return EmailError::temporary(format!("Amazon SES rate-limited the send ({code})"));
    }
    if status == 429 || status >= 500 {
        return EmailError::temporary(format!(
            "Amazon SES is temporarily unavailable (HTTP {status}, {code})"
        ));
    }
    EmailError::permanent(format!(
        "Amazon SES rejected the request (HTTP {status}, {code}): {message}"
    ))
}
