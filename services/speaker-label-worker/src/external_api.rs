//! External-API speaker snippet retrieval with Redis caching and
//! `Cache-Control` semantics.

use std::time::Duration;

use anyhow::{Context, bail};
use sap_redis::cache::Cache;

/// A raw audio snippet fetched from an external source.
#[derive(Debug, Clone)]
pub struct UserAudioSnippet {
    /// The caller-supplied user identifier.
    pub user_id: String,
    /// Raw audio bytes (WAV).
    pub audio_bytes: Vec<u8>,
}

/// Deployment-level configuration for the external-API tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalApiConfig {
    /// Fallback TTL when the response carries no `Cache-Control` header.
    pub default_cache_ttl_seconds: u64,
}

impl Default for ExternalApiConfig {
    fn default() -> Self {
        Self {
            default_cache_ttl_seconds: 7200,
        }
    }
}

/// Parsed `Cache-Control` directives relevant to snippet caching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheControl {
    /// `no-store`: never cache the response.
    pub no_store: bool,
    /// `max-age=N`: cache for `N` seconds.
    pub max_age_seconds: Option<u64>,
    /// `must-revalidate`: re-check with the server once past `max-age`.
    pub must_revalidate: bool,
}

impl CacheControl {
    /// Parse a `Cache-Control` header value.
    #[must_use]
    pub fn parse(header: &str) -> Self {
        let mut no_store = false;
        let mut max_age_seconds = None;
        let mut must_revalidate = false;
        for part in header.split(',') {
            let part = part.trim();
            let (name, value) = match part.split_once('=') {
                Some((n, v)) => (n.trim(), Some(v.trim().trim_matches('"'))),
                None => (part, None),
            };
            match name.to_ascii_lowercase().as_str() {
                "no-store" => no_store = true,
                "must-revalidate" => must_revalidate = true,
                "max-age" => max_age_seconds = value.and_then(|v| v.parse::<u64>().ok()),
                _ => {}
            }
        }
        Self {
            no_store,
            max_age_seconds,
            must_revalidate,
        }
    }

    /// Effective cache TTL: `None` when `no-store` is set, otherwise
    /// `max-age` or the supplied `default` fallback.
    #[must_use]
    pub fn ttl(&self, default: u64) -> Option<u64> {
        if self.no_store {
            None
        } else {
            Some(self.max_age_seconds.unwrap_or(default))
        }
    }
}

/// Fetch raw audio snippets for `user_ids` from the external API, honoring
/// Redis caching and `Cache-Control`.
///
/// A cache hit skips the HTTP call. A miss issues `GET {api_base_url}/api/
/// user-audio-snippets/{user_id}` and stores the raw body with the computed
/// TTL. Responses whose `Content-Type` is JSON or HTML are rejected rather
/// than treated as audio.
///
/// # Errors
///
/// Returns an error on transport failure, non-2xx status, or a non-audio
/// `Content-Type`.
pub async fn fetch_user_snippets(
    api_base_url: &str,
    user_ids: &[String],
    cache: &mut Cache,
    config: &ExternalApiConfig,
) -> anyhow::Result<Vec<UserAudioSnippet>> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("build HTTP client")?;

    let mut out = Vec::with_capacity(user_ids.len());
    for user_id in user_ids {
        let key = format!("rag:external_api:{user_id}");
        if let Some(bytes) = cache.get(&key).await.context("read snippet cache")? {
            out.push(UserAudioSnippet {
                user_id: user_id.clone(),
                audio_bytes: bytes,
            });
            continue;
        }

        let url = format!("{api_base_url}/api/user-audio-snippets/{user_id}");
        let response = client
            .get(&url)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;

        if !response.status().is_success() {
            bail!("snippet fetch for {user_id} returned {}", response.status());
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if content_type.starts_with("application/json") || content_type.starts_with("text/html") {
            bail!("unexpected Content-Type '{content_type}' for user {user_id}");
        }

        let cache_control = response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .map(CacheControl::parse);

        let bytes = response
            .bytes()
            .await
            .context("read snippet body")?
            .to_vec();

        if let Some(ttl) = cache_control
            .as_ref()
            .and_then(|cc| cc.ttl(config.default_cache_ttl_seconds))
        {
            cache
                .set(&key, &bytes, ttl)
                .await
                .context("store snippet cache")?;
        }

        out.push(UserAudioSnippet {
            user_id: user_id.clone(),
            audio_bytes: bytes,
        });
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_no_store() {
        let cc = CacheControl::parse("no-store");
        assert!(cc.no_store);
        assert_eq!(cc.ttl(7200), None);
    }

    #[test]
    fn parse_max_age() {
        let cc = CacheControl::parse("max-age=3600");
        assert_eq!(cc.max_age_seconds, Some(3600));
        assert_eq!(cc.ttl(7200), Some(3600));
    }

    #[test]
    fn parse_must_revalidate() {
        let cc = CacheControl::parse("max-age=60, must-revalidate");
        assert!(cc.must_revalidate);
        assert_eq!(cc.max_age_seconds, Some(60));
        assert_eq!(cc.ttl(7200), Some(60));
    }

    #[test]
    fn parse_multiple_directives() {
        let cc = CacheControl::parse("max-age=120, public, must-revalidate");
        assert_eq!(cc.max_age_seconds, Some(120));
        assert!(cc.must_revalidate);
        assert!(!cc.no_store);
    }

    #[test]
    fn parse_no_store_wins_over_max_age() {
        let cc = CacheControl::parse("no-store, max-age=60");
        assert!(cc.no_store);
        assert_eq!(cc.ttl(7200), None);
    }

    #[test]
    fn parse_case_insensitive_and_unknown() {
        let cc = CacheControl::parse("MAX-AGE=30, immutable, no-cache");
        assert_eq!(cc.max_age_seconds, Some(30));
    }

    #[test]
    fn ttl_falls_back_to_default() {
        let cc = CacheControl::parse("public");
        assert_eq!(cc.ttl(7200), Some(7200));
    }
}
