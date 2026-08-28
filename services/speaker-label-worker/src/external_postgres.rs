//! External-Postgres speaker snippet retrieval with strict identifier
//! sanitization and ephemeral connections.

use anyhow::{Context, bail};
use sqlx::Connection;
use sqlx::Row;

use crate::embedding::decode_wav_bytes;
use crate::external_api::UserAudioSnippet;

/// Result of fetching snippets from an external Postgres database.
#[derive(Debug, Default)]
pub struct FetchResult {
    /// Successfully fetched, decodable snippets.
    pub snippets: Vec<UserAudioSnippet>,
    /// User ids whose fetched bytes did not decode as valid audio.
    pub decode_failures: Vec<String>,
}

/// Validate a SQL identifier against the strict allowlist
/// `^[A-Za-z_][A-Za-z0-9_]*$`.
///
/// Invalid identifiers are rejected outright (never escaped or transformed);
/// the returned error names the failing identifier and shows the value.
///
/// # Errors
///
/// Returns an error when `value` is empty, starts with a digit, or contains a
/// character outside `[A-Za-z0-9_]`.
pub fn validate_identifier(name: &str, value: &str) -> anyhow::Result<()> {
    let valid = is_valid_identifier(value);
    if !valid {
        bail!("invalid SQL identifier for {name}: '{value}' (must match ^[A-Za-z_][A-Za-z0-9_]*$)");
    }
    Ok(())
}

/// Manual equivalent of the allowlist regex `^[A-Za-z_][A-Za-z0-9_]*$`.
#[must_use]
pub fn is_valid_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Fetch `bytea` audio snippets for `user_ids` from an external Postgres
/// database using a single ephemeral connection.
///
/// Identifiers (`table_name`, `user_id_column`, `audio_snippet_column`) are
/// validated against the strict allowlist before any SQL is built, then
/// double-quoted in the query. User-id *values* are passed via a parameterized
/// `$1` binding, never interpolated.
///
/// # Errors
///
/// Returns an error on invalid identifiers, connection failure, or query
/// failure. Per-user decode failures are collected in [`FetchResult::decode_failures`]
/// rather than aborting the whole fetch.
pub async fn fetch_snippets_from_external_pg(
    postgres_url: &str,
    table_name: &str,
    user_id_column: &str,
    audio_snippet_column: &str,
    user_ids: &[String],
) -> anyhow::Result<FetchResult> {
    validate_identifier("table_name", table_name)?;
    validate_identifier("user_id_column", user_id_column)?;
    validate_identifier("audio_snippet_column", audio_snippet_column)?;

    let sql = format!(
        "SELECT \"{user_id_column}\", \"{audio_snippet_column}\" \
         FROM \"{table_name}\" WHERE \"{user_id_column}\" = ANY($1)"
    );

    let mut conn = sqlx::PgConnection::connect(postgres_url)
        .await
        .context("connect to external postgres")?;

    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(user_ids)
        .fetch_all(&mut conn)
        .await
        .context("fetch external snippets")?;

    let mut result = FetchResult::default();
    for row in rows {
        let user_id: String = row.get(0);
        let audio_bytes: Vec<u8> = row.get(1);
        if decode_wav_bytes(&audio_bytes).is_ok() {
            result.snippets.push(UserAudioSnippet {
                user_id,
                audio_bytes,
            });
        } else {
            result.decode_failures.push(user_id);
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_identifiers_pass() {
        for id in [
            "users",
            "user_id",
            "audio_snippet",
            "MyTable",
            "column_1",
            "_private",
        ] {
            assert!(is_valid_identifier(id), "{id} should be valid");
            assert!(validate_identifier("table_name", id).is_ok());
        }
    }

    #[test]
    fn invalid_identifiers_rejected() {
        for id in [
            "table; DROP TABLE users--",
            "\"quoted\"",
            "table name",
            "1table",
            "",
            "col@bad",
        ] {
            assert!(!is_valid_identifier(id), "{id} should be invalid");
            let err = validate_identifier("table_name", id).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains(id), "error names the value: {msg}");
        }
    }

    #[test]
    fn validate_identifier_names_field() {
        let err = validate_identifier("audio_snippet_column", "bad column").unwrap_err();
        assert!(err.to_string().contains("audio_snippet_column"));
    }
}
