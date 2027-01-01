//! Amazon SNS notification signature verification for SES bounce/complaint events.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use rsa::PublicKey;
use rsa::pkcs1::DecodeRsaPublicKey;
use serde_json::Value;
use url::Url;
use x509_parser::pem::parse_x509_pem;
use x509_parser::prelude::parse_x509_certificate;

/// Outbound HTTP operations needed for SNS confirmation and certificate fetch.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait SnsHttp: Send + Sync {
    /// Fetches the PEM signing certificate from a validated SNS URL.
    async fn fetch_cert(&self, url: &str) -> Result<String, String>;
    /// Confirms an SNS subscription via its validated SubscribeURL.
    async fn confirm_subscription(&self, url: &str) -> Result<(), String>;
}

struct PublicSnsHttp {
    client: reqwest::Client,
}

impl PublicSnsHttp {
    fn new() -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { client }
    }
}

#[async_trait]
impl SnsHttp for PublicSnsHttp {
    async fn fetch_cert(&self, url: &str) -> Result<String, String> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|error| format!("SNS certificate fetch failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "SNS certificate fetch returned HTTP {}",
                response.status()
            ));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| format!("SNS certificate read failed: {error}"))?;
        if bytes.len() > 1_048_576 {
            return Err("SNS certificate exceeds 1 MiB".into());
        }
        String::from_utf8(bytes.to_vec()).map_err(|_| "SNS certificate was not UTF-8".to_owned())
    }

    async fn confirm_subscription(&self, url: &str) -> Result<(), String> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|error| format!("SNS subscription confirmation failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "SNS subscription confirmation returned HTTP {}",
                response.status()
            ));
        }
        Ok(())
    }
}

/// Verified SNS envelope type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnsMessageKind {
    /// SES event notification carrying a JSON `Message` payload.
    Notification,
    /// SNS subscription confirmation that was verified and confirmed.
    SubscriptionConfirmation,
    /// SNS unsubscribe confirmation.
    UnsubscribeConfirmation,
}

/// Verified SNS message returned after signature and topic checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnsMessage {
    /// Verified message kind.
    pub kind: SnsMessageKind,
    /// Verified topic ARN.
    pub topic_arn: String,
    /// Raw `Message` string.
    pub message: String,
}

/// Verifies SNS signatures, topic ARNs, and certificate hosts before trusted handling.
#[derive(Clone)]
pub struct SnsVerifier {
    topic_arn: String,
    http: Arc<dyn SnsHttp>,
    certificates: Arc<Mutex<HashMap<String, Arc<PublicKey>>>>,
}

impl std::fmt::Debug for SnsVerifier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SnsVerifier")
            .field("topic_arn", &self.topic_arn)
            .finish()
    }
}

impl SnsVerifier {
    /// Creates a verifier using public HTTPS for certificate fetch and confirmation.
    #[must_use]
    pub fn new(topic_arn: String) -> Self {
        Self::with_http(topic_arn, Arc::new(PublicSnsHttp::new()))
    }

    /// Creates a verifier with an explicit HTTP seam (tests/local tooling).
    #[must_use]
    pub fn with_http(topic_arn: String, http: Arc<dyn SnsHttp>) -> Self {
        Self {
            topic_arn,
            http,
            certificates: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Verifies an SNS envelope and confirms subscriptions after verification.
    pub async fn verify(&self, body: &[u8]) -> Result<SnsMessage, String> {
        let envelope: Value =
            serde_json::from_slice(body).map_err(|error| format!("invalid SNS JSON: {error}"))?;
        let message_type = field(&envelope, "Type")?;
        let topic_arn = field(&envelope, "TopicArn")?;
        if topic_arn != self.topic_arn {
            return Err("SNS topic ARN does not match the configured topic".into());
        }
        let message_id = field(&envelope, "MessageId")?;
        let timestamp = field(&envelope, "Timestamp")?;
        let signature = field(&envelope, "Signature")?;
        let signature_version = field(&envelope, "SignatureVersion")?;
        let cert_url = field(&envelope, "SigningCertURL")?;
        validate_sns_cert_url(cert_url)?;
        let message = field(&envelope, "Message")?;
        let canonical = match message_type {
            "Notification" => {
                let subject = envelope.get("Subject").and_then(Value::as_str);
                canonical_notification(
                    message,
                    message_id,
                    subject,
                    timestamp,
                    topic_arn,
                    message_type,
                )
            }
            "SubscriptionConfirmation" | "UnsubscribeConfirmation" => {
                let subscribe_url = field(&envelope, "SubscribeURL")?;
                let token = field(&envelope, "Token")?;
                canonical_subscription(
                    message,
                    message_id,
                    subscribe_url,
                    timestamp,
                    token,
                    topic_arn,
                    message_type,
                )
            }
            _ => return Err("unknown SNS message type".into()),
        };
        let signature = base64::engine::general_purpose::STANDARD
            .decode(signature)
            .map_err(|_| "SNS signature is not valid base64".to_owned())?;
        let public_key = self.public_key(cert_url).await?;
        match signature_version {
            "1" => public_key
                .pkcs1v15_verify::<sha1::Sha1>(canonical.as_bytes(), &signature)
                .map_err(|_| "SNS SHA1 signature verification failed".to_owned())?,
            "2" => public_key
                .pkcs1v15_verify::<sha2::Sha256>(canonical.as_bytes(), &signature)
                .map_err(|_| "SNS SHA256 signature verification failed".to_owned())?,
            _ => return Err("unsupported SNS signature version".into()),
        }
        let kind = match message_type {
            "Notification" => SnsMessageKind::Notification,
            "SubscriptionConfirmation" => {
                let subscribe_url = field(&envelope, "SubscribeURL")?;
                validate_sns_confirm_url(subscribe_url)?;
                self.http.confirm_subscription(subscribe_url).await?;
                SnsMessageKind::SubscriptionConfirmation
            }
            _ => SnsMessageKind::UnsubscribeConfirmation,
        };
        Ok(SnsMessage {
            kind,
            topic_arn: topic_arn.to_owned(),
            message: message.to_owned(),
        })
    }

    async fn public_key(&self, url: &str) -> Result<Arc<PublicKey>, String> {
        if let Some(key) = self
            .certificates
            .lock()
            .ok()
            .and_then(|cache| cache.get(url).cloned())
        {
            return Ok(key);
        }
        let pem = self.http.fetch_cert(url).await?;
        let key = parse_certificate_public_key(&pem)?;
        let key = Arc::new(key);
        if let Ok(mut cache) = self.certificates.lock() {
            cache.insert(url.to_owned(), Arc::clone(&key));
        }
        Ok(key)
    }
}

fn field<'a>(envelope: &'a Value, name: &str) -> Result<&'a str, String> {
    envelope
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("SNS message is missing {name}"))
}

fn canonical_notification(
    message: &str,
    message_id: &str,
    subject: Option<&str>,
    timestamp: &str,
    topic_arn: &str,
    message_type: &str,
) -> String {
    let mut out = String::new();
    for value in [message, message_id] {
        out.push_str(value);
        out.push('\n');
    }
    if let Some(subject) = subject {
        out.push_str(subject);
        out.push('\n');
    }
    for value in [timestamp, topic_arn, message_type] {
        out.push_str(value);
        out.push('\n');
    }
    out
}

fn canonical_subscription(
    message: &str,
    message_id: &str,
    subscribe_url: &str,
    timestamp: &str,
    token: &str,
    topic_arn: &str,
    message_type: &str,
) -> String {
    let mut out = String::new();
    for value in [
        message,
        message_id,
        subscribe_url,
        timestamp,
        token,
        topic_arn,
        message_type,
    ] {
        out.push_str(value);
        out.push('\n');
    }
    out
}

fn parse_certificate_public_key(pem: &str) -> Result<PublicKey, String> {
    let (_, pem) = parse_x509_pem(pem.as_bytes())
        .map_err(|_| "SNS certificate is not valid PEM".to_owned())?;
    let (_, certificate) = parse_x509_certificate(&pem.contents)
        .map_err(|_| "SNS certificate is not valid X.509".to_owned())?;
    let key_der = certificate.public_key().subject_public_key.data.as_ref();
    PublicKey::from_pkcs1_der(key_der)
        .map_err(|_| "SNS certificate public key is not RSA".to_owned())
}

fn validate_sns_host(url: &Url) -> Result<(), String> {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err("SNS URL must be HTTPS without credentials".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "SNS URL has no host".to_owned())?
        .to_ascii_lowercase();
    let parts: Vec<&str> = host.split('.').collect();
    let valid = host == "sns.amazonaws.com"
        || (parts.len() == 4 && parts[0] == "sns" && parts[2] == "amazonaws" && parts[3] == "com");
    if !valid {
        return Err("SNS URL host is not an AWS SNS endpoint".into());
    }
    Ok(())
}

fn validate_sns_cert_url(value: &str) -> Result<(), String> {
    let url = Url::parse(value).map_err(|_| "SNS SigningCertURL is invalid".to_owned())?;
    validate_sns_host(&url)?;
    if !url.path().ends_with(".pem") && !url.path().ends_with(".crt") {
        return Err("SNS SigningCertURL must point to a certificate file".into());
    }
    Ok(())
}

fn validate_sns_confirm_url(value: &str) -> Result<(), String> {
    let url = Url::parse(value).map_err(|_| "SNS SubscribeURL is invalid".to_owned())?;
    validate_sns_host(&url)
}

#[cfg(test)]
mod tests {
    use super::{validate_sns_cert_url, validate_sns_confirm_url};

    #[test]
    fn sns_urls_are_restricted_to_amazonaws_https_endpoints() {
        assert!(
            validate_sns_cert_url(
                "https://sns.us-east-1.amazonaws.com/SimpleNotificationService-test.pem"
            )
            .is_ok()
        );
        assert!(
            validate_sns_confirm_url(
                "https://sns.us-east-1.amazonaws.com/?Action=ConfirmSubscription"
            )
            .is_ok()
        );
        for url in [
            "http://sns.us-east-1.amazonaws.com/cert.pem",
            "https://sns.us-east-1.amazonaws.com.evil.test/cert.pem",
            "https://evil.test/sns.us-east-1.amazonaws.com/cert.pem",
            "https://user:pass@sns.us-east-1.amazonaws.com/cert.pem",
            "https://sns.us-east-1.amazonaws.com/not-a-cert",
            "https://127.0.0.1/cert.pem",
        ] {
            assert!(
                validate_sns_cert_url(url).is_err(),
                "{url} must be rejected"
            );
        }
    }
}
