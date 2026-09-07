//! Authentication configuration: signing key and token lifetimes.

use crate::error::AuthError;

/// Default access token lifetime in seconds (2 hours).
pub const DEFAULT_ACCESS_TOKEN_TTL: u64 = 7_200;
/// Default refresh token lifetime in seconds (24 hours).
pub const DEFAULT_REFRESH_TOKEN_TTL: u64 = 86_400;
/// Minimum allowed signing key length in bytes.
pub const MIN_SIGNING_KEY_LENGTH: usize = 32;

/// Configuration for HMAC token minting and validation.
#[derive(Debug, Clone)]
pub struct AuthConfig {
    /// HMAC-SHA256 signing key. Loaded from `SAP_AUTH_SECRET` or a mounted
    /// `SAP_AUTH_SECRET_FILE`; never hardcoded.
    pub signing_key: Vec<u8>,
    /// Access token lifetime in seconds (default 2 hours).
    pub access_token_ttl: u64,
    /// Refresh token lifetime in seconds (default 24 hours).
    pub refresh_token_ttl: u64,
}

impl AuthConfig {
    /// Build a config from an explicit key, validating the minimum key length.
    ///
    /// # Errors
    ///
    /// Returns [`AuthError::KeyTooShort`] when `signing_key` is shorter than
    /// [`MIN_SIGNING_KEY_LENGTH`] bytes.
    pub fn new(
        signing_key: Vec<u8>,
        access_token_ttl: u64,
        refresh_token_ttl: u64,
    ) -> Result<Self, AuthError> {
        if signing_key.len() < MIN_SIGNING_KEY_LENGTH {
            return Err(AuthError::KeyTooShort {
                actual: signing_key.len(),
                minimum: MIN_SIGNING_KEY_LENGTH,
            });
        }
        Ok(Self {
            signing_key,
            access_token_ttl,
            refresh_token_ttl,
        })
    }

    /// Load configuration from the environment, panicking on any failure.
    ///
    /// This is the production entry point. Fail-closed behaviour: a missing,
    /// empty, or too-short signing key aborts startup rather than serving with
    /// a weak or default secret.
    #[must_use]
    pub fn from_env() -> Self {
        Self::try_from_env().unwrap_or_else(|e| panic!("auth config: {e}"))
    }

    /// Load configuration from the environment.
    ///
    /// Resolution order:
    /// 1. `SAP_AUTH_SECRET` env var (used verbatim as the key).
    /// 2. `SAP_AUTH_SECRET_FILE` env var (path to a mounted secret file).
    /// 3. Otherwise [`AuthError::MissingSecret`].
    ///
    /// # Errors
    ///
    /// Returns [`AuthError::MissingSecret`], [`AuthError::SecretFileRead`], or
    /// [`AuthError::KeyTooShort`] as appropriate.
    pub fn try_from_env() -> Result<Self, AuthError> {
        let signing_key = read_secret()?;
        Self::new(
            signing_key,
            read_ttl("SAP_AUTH_ACCESS_TOKEN_TTL", DEFAULT_ACCESS_TOKEN_TTL),
            read_ttl("SAP_AUTH_REFRESH_TOKEN_TTL", DEFAULT_REFRESH_TOKEN_TTL),
        )
    }
}

fn read_ttl(var: &str, default: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

/// Read the signing key from the environment or a mounted secret file.
fn read_secret() -> Result<Vec<u8>, AuthError> {
    if let Ok(secret) = std::env::var("SAP_AUTH_SECRET") {
        let trimmed = secret.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.as_bytes().to_vec());
        }
    }

    if let Ok(path) = std::env::var("SAP_AUTH_SECRET_FILE") {
        let path = path.trim();
        if !path.is_empty() {
            let contents = std::fs::read_to_string(path)
                .map_err(|e| AuthError::SecretFileRead(format!("{path}: {e}")))?;
            let trimmed = contents.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.as_bytes().to_vec());
            }
        }
    }

    Err(AuthError::MissingSecret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_rejects_short_key() {
        let err = AuthConfig::new(vec![0u8; 31], 7_200, 86_400).unwrap_err();
        assert!(matches!(
            err,
            AuthError::KeyTooShort {
                actual: 31,
                minimum: MIN_SIGNING_KEY_LENGTH
            }
        ));
    }

    #[test]
    fn new_accepts_32_byte_key() {
        let cfg = AuthConfig::new(vec![0u8; 32], 7_200, 86_400).unwrap();
        assert_eq!(cfg.access_token_ttl, 7_200);
        assert_eq!(cfg.refresh_token_ttl, 86_400);
    }

    #[test]
    fn defaults_are_sane() {
        assert_eq!(DEFAULT_ACCESS_TOKEN_TTL, 7_200);
        assert_eq!(DEFAULT_REFRESH_TOKEN_TTL, 86_400);
    }

    // The following tests manipulate process-global env vars. A mutex serializes
    // them so they never observe each other's transient state.

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[allow(unsafe_code)]
    fn set_var(key: &str, value: &str) {
        unsafe { std::env::set_var(key, value) };
    }

    #[allow(unsafe_code)]
    fn remove_var(key: &str) {
        unsafe { std::env::remove_var(key) };
    }

    fn with_clean_env<F: FnOnce() -> R, R>(f: F) -> R {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        remove_var("SAP_AUTH_SECRET");
        remove_var("SAP_AUTH_SECRET_FILE");
        f()
    }

    #[test]
    fn from_env_reads_secret() {
        with_clean_env(|| {
            let key = "c".repeat(64);
            set_var("SAP_AUTH_SECRET", &key);
            let cfg = AuthConfig::try_from_env().unwrap();
            assert_eq!(cfg.signing_key, key.as_bytes().to_vec());
        });
    }

    #[test]
    fn from_env_reads_secret_file() {
        with_clean_env(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("secret");
            std::fs::write(&path, "c".repeat(64)).unwrap();
            set_var("SAP_AUTH_SECRET_FILE", path.to_str().unwrap());
            let cfg = AuthConfig::try_from_env().unwrap();
            assert_eq!(cfg.signing_key, vec![b'c'; 64]);
        });
    }

    #[test]
    fn from_env_prefers_var_over_file() {
        with_clean_env(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("secret");
            std::fs::write(&path, "f".repeat(64)).unwrap();
            set_var("SAP_AUTH_SECRET_FILE", path.to_str().unwrap());
            set_var("SAP_AUTH_SECRET", &"v".repeat(64));
            let cfg = AuthConfig::try_from_env().unwrap();
            assert_eq!(cfg.signing_key, vec![b'v'; 64]);
        });
    }

    #[test]
    #[should_panic]
    fn from_env_panics_on_missing() {
        with_clean_env(|| {
            let _ = AuthConfig::from_env();
        });
    }

    #[test]
    #[should_panic]
    fn from_env_panics_on_short_key() {
        with_clean_env(|| {
            set_var("SAP_AUTH_SECRET", "too-short");
            let _ = AuthConfig::from_env();
        });
    }
}
