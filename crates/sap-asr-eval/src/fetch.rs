//! Checked corpus media download.

use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::manifest::{Access, Corpus};

/// Outcome of checking a corpus data directory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FetchSummary {
    /// Files downloaded and verified.
    pub downloaded: usize,
    /// Existing files verified.
    pub verified: usize,
    /// Restricted files without a download location that were not present.
    pub missing_restricted: usize,
}

/// Downloads missing public media and verifies every present file.
#[tracing::instrument(skip_all, level = "debug", fields(items = corpus.items.len()))]
pub async fn fetch_corpus(
    corpus: &Corpus,
    data_dir: impl AsRef<Path>,
) -> Result<FetchSummary, FetchError> {
    let data_dir = data_dir.as_ref();
    let mut summary = FetchSummary::default();
    for item in &corpus.items {
        let destination = data_dir.join(&item.audio.path);
        if destination.exists() {
            verify_file(&destination, &item.audio.sha256).await?;
            summary.verified += 1;
            continue;
        }
        let Some(url) = &item.audio.url else {
            if item.access == Access::Restricted {
                summary.missing_restricted += 1;
                continue;
            }
            return Err(FetchError::MissingSource {
                id: item.id.clone(),
                path: destination,
            });
        };
        download(&item.id, url, &destination, &item.audio.sha256).await?;
        summary.downloaded += 1;
    }
    Ok(summary)
}

#[tracing::instrument(level = "debug", skip_all, fields(id, url))]
async fn download(
    id: &str,
    url: &str,
    destination: &Path,
    expected: &str,
) -> Result<(), FetchError> {
    let response = reqwest::get(url)
        .await
        .map_err(|error| FetchError::Request {
            id: id.to_owned(),
            message: error.to_string(),
        })?;
    if !response.status().is_success() {
        return Err(FetchError::Request {
            id: id.to_owned(),
            message: format!("server returned {}", response.status()),
        });
    }
    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let temporary = temporary_path(destination);
    let result = write_download(id, response, &temporary, expected).await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
        return result;
    }
    tokio::fs::rename(&temporary, destination).await?;
    Ok(())
}

#[tracing::instrument(level = "trace", skip_all, fields(id))]
async fn write_download(
    id: &str,
    response: reqwest::Response,
    path: &Path,
    expected: &str,
) -> Result<(), FetchError> {
    let mut file = tokio::fs::File::create(path).await?;
    let mut hasher = Sha256::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| FetchError::Request {
            id: id.to_owned(),
            message: error.to_string(),
        })?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    let actual = digest_hex(&hasher.finalize());
    if actual != expected {
        return Err(FetchError::Checksum {
            id: id.to_owned(),
            expected: expected.to_owned(),
            actual,
        });
    }
    Ok(())
}

fn digest_hex(digest: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

#[tracing::instrument(level = "trace", skip_all, fields(path = %path.display()))]
async fn verify_file(path: &Path, expected: &str) -> Result<(), FetchError> {
    use tokio::io::AsyncReadExt;

    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual = digest_hex(&hasher.finalize());
    if actual != expected {
        return Err(FetchError::Checksum {
            id: path.display().to_string(),
            expected: expected.to_owned(),
            actual,
        });
    }
    Ok(())
}

fn temporary_path(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(format!(".{}.part", std::process::id()));
    PathBuf::from(name)
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// A file operation failed.
    #[error("media file operation failed: {0}")]
    Io(#[from] std::io::Error),
    /// A public recording has neither media nor a download location.
    #[error(
        "item {id:?} is missing {path:?}; run its acquisition recipe or add a direct source URL"
    )]
    MissingSource {
        /// Item identifier.
        id: String,
        /// Expected local path.
        path: PathBuf,
    },
    /// Downloading failed.
    #[error("cannot download item {id:?}: {message}")]
    Request {
        /// Item identifier.
        id: String,
        /// Failure description.
        message: String,
    },
    /// The file does not match the manifest.
    #[error("checksum mismatch for {id:?}: expected {expected}, got {actual}")]
    Checksum {
        /// Item identifier or path.
        id: String,
        /// Manifest digest.
        expected: String,
        /// Digest of the file on disk.
        actual: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{
        AudioSource, Item, License, Origin, Reference, ReferenceKind, Segment, Split,
    };

    fn item(access: Access) -> Item {
        Item {
            id: "one".into(),
            domain: "misc".into(),
            session: "s1".into(),
            split: Split::Test,
            access,
            origin: Origin::Natural,
            audio: AudioSource {
                path: "audio/one.wav".into(),
                url: None,
                sha256: "a".repeat(64),
            },
            source: None,
            license: License {
                spdx: "LicenseRef-private".into(),
                url: String::new(),
                attribution: String::new(),
            },
            reference: Reference {
                kind: ReferenceKind::HumanVerified,
                segments: vec![Segment {
                    language: "en".into(),
                    text: "hello".into(),
                }],
            },
        }
    }

    #[tokio::test]
    async fn missing_restricted_items_without_a_source_are_skipped() {
        let directory = tempfile::tempdir().unwrap();
        let corpus = Corpus {
            schema: 1,
            version: "v1".into(),
            items: vec![item(Access::Restricted)],
            coverage: None,
        };
        let summary = fetch_corpus(&corpus, directory.path()).await.unwrap();
        assert_eq!(summary.missing_restricted, 1);
    }

    #[tokio::test]
    async fn present_files_must_match_the_manifest() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("audio/one.wav");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"hello").unwrap();
        let mut item = item(Access::Restricted);
        item.audio.sha256 = digest_hex(&Sha256::digest(b"hello"));
        let corpus = Corpus {
            schema: 1,
            version: "v1".into(),
            items: vec![item],
            coverage: None,
        };
        let summary = fetch_corpus(&corpus, directory.path()).await.unwrap();
        assert_eq!(summary.verified, 1);

        std::fs::write(&path, b"changed").unwrap();
        assert!(matches!(
            fetch_corpus(&corpus, directory.path()).await,
            Err(FetchError::Checksum { .. })
        ));
    }
}
