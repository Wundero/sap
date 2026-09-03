//! Security helpers shared across services.

use std::net::IpAddr;

/// Validate a webhook URL before it is used to deliver transcripts.
///
/// Prevents server-side request forgery (SSRF). Always rejects non-HTTP(S)
/// schemes (`file://`, `gopher://`, …). When `allow_private` is false (the
/// production default), also rejects hosts resolving to non-public addresses
/// (`localhost`, loopback, private, link-local, unspecified).
///
/// # Errors
///
/// Returns a human-readable reason when the URL is rejected.
pub fn validate_webhook_url(value: &str, allow_private: bool) -> Result<(), String> {
    let parsed = url::Url::parse(value).map_err(|e| format!("invalid webhook URL: {e}"))?;

    match parsed.scheme() {
        "http" | "https" => {}
        other => return Err(format!("unsupported webhook URL scheme: {other}")),
    }

    if allow_private {
        return Ok(());
    }

    let host = parsed.host().ok_or("webhook URL is missing a host")?;

    match host {
        url::Host::Ipv4(ip) if ip_is_private(IpAddr::V4(ip)) => {
            return Err(format!(
                "webhook URL resolves to a non-public address: {ip}"
            ));
        }
        url::Host::Ipv6(ip) if ip_is_private(IpAddr::V6(ip)) => {
            return Err(format!(
                "webhook URL resolves to a non-public address: {ip}"
            ));
        }
        url::Host::Domain(domain) if domain.eq_ignore_ascii_case("localhost") => {
            return Err("webhook URL must not target localhost".to_string());
        }
        _ => {}
    }

    Ok(())
}

/// Returns true for addresses that must never be reached by an outbound
/// service request (SSRF guard).
fn ip_is_private(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    };

    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_public_https() {
        assert!(validate_webhook_url("https://example.com/hook", false).is_ok());
        assert!(validate_webhook_url("http://example.com:8080/x", false).is_ok());
    }

    #[test]
    fn rejects_non_http_schemes() {
        assert!(validate_webhook_url("file:///etc/passwd", false).is_err());
        assert!(validate_webhook_url("gopher://example.com", false).is_err());
    }

    #[test]
    fn allow_private_permits_loopback_but_still_rejects_file() {
        assert!(validate_webhook_url("http://127.0.0.1:9999/hook", true).is_ok());
        assert!(validate_webhook_url("http://localhost:3000", true).is_ok());
        assert!(validate_webhook_url("file:///etc/passwd", true).is_err());
    }

    #[test]
    fn rejects_localhost_and_loopback() {
        assert!(validate_webhook_url("http://localhost:3000", false).is_err());
        assert!(validate_webhook_url("http://127.0.0.1:6379", false).is_err());
        assert!(validate_webhook_url("http://[::1]", false).is_err());
    }

    #[test]
    fn rejects_private_and_link_local() {
        assert!(validate_webhook_url("http://10.0.0.1", false).is_err());
        assert!(validate_webhook_url("http://192.168.1.1", false).is_err());
        assert!(validate_webhook_url("http://172.16.0.1", false).is_err());
        assert!(
            validate_webhook_url("http://169.254.169.254/latest/meta-data", false).is_err()
        );
    }

    #[test]
    fn rejects_mapped_ipv4_in_ipv6() {
        assert!(validate_webhook_url("http://[::ffff:127.0.0.1]", false).is_err());
    }

    #[test]
    fn rejects_malformed_urls() {
        assert!(validate_webhook_url("not a url", false).is_err());
        assert!(validate_webhook_url("", false).is_err());
    }
}
