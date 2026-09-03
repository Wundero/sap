//! Webhook delivery — best-effort POST with single retry.
//!
//! Never fails the job. Errors are logged and swallowed.

use sap_core::types::TranscriptResult;
use std::time::Duration;
use tracing::{error, warn};

/// Post a [`TranscriptResult`] to a webhook URL with a 30-second timeout.
///
/// Retries once on transient failures (5xx, connection errors, timeouts).
/// Never fails — webhook errors are logged, not propagated.
pub async fn deliver_webhook(url: &str, result: &TranscriptResult) {
    if let Err(e) = sap_core::security::validate_webhook_url(url) {
        error!(url = %url, error = %e, "webhook URL failed validation; not delivering");
        return;
    }

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build webhook HTTP client");

    match send_once(&client, url, result).await {
        Ok(true) => return,
        Ok(false) => {
            warn!(url = %url, "webhook returned non-success, retrying once");
        }
        Err(e) => {
            warn!(url = %url, error = %e, "webhook connection error, retrying once");
        }
    }

    // Single retry
    match send_once(&client, url, result).await {
        Ok(true) => {}
        Ok(false) => {
            error!(url = %url, "webhook retry returned non-success; delivery failed");
        }
        Err(e) => {
            error!(url = %url, error = %e, "webhook delivery ultimately failed");
        }
    }
}

/// Send a single POST request. Returns `Ok(true)` on 2xx, `Ok(false)` on
/// non-2xx, and `Err` on connection/timeout/serialization errors.
async fn send_once(
    client: &reqwest::Client,
    url: &str,
    result: &TranscriptResult,
) -> Result<bool, reqwest::Error> {
    let response = client
        .post(url)
        .json(result)
        .timeout(Duration::from_secs(30))
        .send()
        .await?;

    Ok(response.status().is_success())
}
