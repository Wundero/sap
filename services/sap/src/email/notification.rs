//! Public SES/SNS notification receiver with signature verification.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::Value;

use crate::api::{ApiError, AppState};
use crate::email::SnsMessageKind;

const MAX_NOTIFICATION_BYTES: usize = 262_144;

/// Receives an SNS-delivered SES event notification.
///
/// The SNS signature, topic ARN, certificate URL host, and subscription
/// confirmation are verified before bounce/complaint recipients are trusted.
pub(crate) async fn ses_notifications(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    if body.len() > MAX_NOTIFICATION_BYTES {
        return Err(ApiError::BadRequest(
            "SES notification exceeds 256 KiB".into(),
        ));
    }
    let runtime = state.email.as_ref().ok_or_else(|| {
        ApiError::Unavailable(
            "email is not configured; set email.backend to ses and configure the notification topic"
                .into(),
        )
    })?;
    let verifier = runtime.sns().ok_or_else(|| {
        ApiError::Unavailable(
            "SES notification topic is not configured (email.ses.notification_topic_arn)".into(),
        )
    })?;
    let message = verifier
        .verify(&body)
        .await
        .map_err(|error| ApiError::BadRequest(format!("SNS verification failed: {error}")))?;
    match message.kind {
        SnsMessageKind::SubscriptionConfirmation | SnsMessageKind::UnsubscribeConfirmation => {
            Ok(StatusCode::OK)
        }
        SnsMessageKind::Notification => {
            let event: Value = serde_json::from_str(&message.message)
                .map_err(|_| ApiError::BadRequest("SES event payload is not JSON".into()))?;
            let notification_type = event
                .get("notificationType")
                .or_else(|| event.get("eventType"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let kind = match notification_type {
                "Bounce" => "bounce",
                "Complaint" => "complaint",
                _ => return Ok(StatusCode::NO_CONTENT),
            };
            let provider_message_id = event
                .pointer("/mail/messageId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let addresses = ses_event_addresses(&event, notification_type);
            state
                .store
                .record_email_provider_event(kind, provider_message_id.as_deref(), &addresses)
                .await?;
            Ok(StatusCode::NO_CONTENT)
        }
    }
}

fn ses_event_addresses(event: &Value, notification_type: &str) -> Vec<String> {
    let recipients = match notification_type {
        "Bounce" => event.pointer("/bounce/bouncedRecipients"),
        "Complaint" => event.pointer("/complaint/complainedRecipients"),
        _ => None,
    };
    let mut addresses: Vec<String> = recipients
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|recipient| {
            recipient
                .get("emailAddress")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    if addresses.is_empty()
        && let Some(destination) = event.pointer("/mail/destination").and_then(Value::as_array)
    {
        addresses = destination
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    addresses
}
