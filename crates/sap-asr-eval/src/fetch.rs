//! Checked corpus media download.

use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::manifest::{Access, Corpus, Item};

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

enum FileOutcome {
    Downloaded,
    Verified,
    MissingRestricted,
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
        let mut files: Vec<(String, &str, Option<&str>, &str)> = Vec::new();
        files.push((
            item.audio.path.clone(),
            "media",
            item.audio.url.as_deref(),
            item.audio.sha256.as_str(),
        ));
        for variant in item.audio.variants.values() {
            files.push((
                variant.path.clone(),
                "variant",
                variant.url.as_deref(),
                variant.sha256.as_str(),
            ));
        }
        if let Some(reference) = &item.reference.file {
            files.push((
                reference.path.clone(),
                "reference",
                reference.url.as_deref(),
                reference.sha256.as_str(),
            ));
        }
        for (relative, kind, url, sha256) in files {
            match ensure_file(item, kind, relative, url, sha256, data_dir).await? {
                FileOutcome::Downloaded => summary.downloaded += 1,
                FileOutcome::Verified => summary.verified += 1,
                FileOutcome::MissingRestricted => summary.missing_restricted += 1,
            }
        }
    }
    Ok(summary)
}

async fn ensure_file(
    item: &Item,
    kind: &str,
    relative: String,
    url: Option<&str>,
    sha256: &str,
    data_dir: &Path,
) -> Result<FileOutcome, FetchError> {
    let destination = data_dir.join(&relative);
    if destination.exists() {
        verify_file(&destination, sha256).await?;
        return Ok(FileOutcome::Verified);
    }
    let Some(url) = url else {
        if item.access == Access::Restricted {
            return Ok(FileOutcome::MissingRestricted);
        }
        return Err(FetchError::MissingSource {
            id: item.id.clone(),
            kind: kind.to_owned(),
            path: destination,
        });
    };
    download(&item.id, url, &destination, sha256).await?;
    Ok(FileOutcome::Downloaded)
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

pub(crate) fn digest_hex(digest: &[u8]) -> String {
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
        "item {id:?} is missing {kind} {path:?}; run its acquisition recipe or add a direct source URL"
    )]
    MissingSource {
        /// Item identifier.
        id: String,
        /// File kind such as `media` or `reference`.
        kind: String,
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
        AudioSource, Item, License, Origin, Reference, ReferenceFile, ReferenceKind, Segment,
        Split, Tags,
    };
    use std::collections::BTreeMap;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    fn item(access: Access) -> Item {
        Item {
            id: "one".into(),
            domain: "misc".into(),
            session: "s1".into(),
            split: Split::Test,
            access,
            origin: Origin::Natural,
            source_id: None,
            allowed_uses: None,
            speaker_count: None,
            tags: Tags::default(),
            audio: AudioSource {
                path: "audio/one.wav".into(),
                url: None,
                sha256: "a".repeat(64),
                variants: BTreeMap::new(),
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
                    speaker: None,
                    start_ms: None,
                    end_ms: None,
                    words: None,
                }],
                file: None,
            },

            keyterms: None,
        }
    }

    #[tokio::test]
    async fn missing_restricted_items_without_a_source_are_skipped() {
        let directory = tempfile::tempdir().unwrap();
        let corpus = Corpus {
            schema: 1,
            version: "v1".into(),
            sources: BTreeMap::new(),
            items: vec![item(Access::Restricted)],
            coverage: None,
            subsets: BTreeMap::new(),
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
            sources: BTreeMap::new(),
            items: vec![item],
            coverage: None,
            subsets: BTreeMap::new(),
        };
        let summary = fetch_corpus(&corpus, directory.path()).await.unwrap();
        assert_eq!(summary.verified, 1);

        std::fs::write(&path, b"changed").unwrap();
        assert!(matches!(
            fetch_corpus(&corpus, directory.path()).await,
            Err(FetchError::Checksum { .. })
        ));
    }

    #[tokio::test]
    async fn fetchable_reference_text_is_downloaded_with_audio() {
        let directory = tempfile::tempdir().unwrap();
        let audio_path = directory.path().join("audio/one.wav");
        std::fs::create_dir_all(audio_path.parent().unwrap()).unwrap();
        std::fs::write(&audio_path, b"audio").unwrap();

        let reference_body = br#"{"segments":[{"language":"en","text":"fetched"}]}"#;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reference_body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.write_all(reference_body).await.unwrap();
        });

        let mut item = item(Access::Public);
        item.audio.sha256 = digest_hex(&Sha256::digest(b"audio"));
        item.license.url = "https://example.test/terms".into();
        item.license.attribution = "Example".into();
        item.source = Some(crate::manifest::Provenance {
            description: "test".into(),
            url: "https://example.test/source".into(),
        });
        item.reference.segments.clear();
        item.reference.file = Some(ReferenceFile {
            path: "references/one.json".into(),
            url: Some(format!("http://{address}/one.json")),
            sha256: digest_hex(&Sha256::digest(reference_body)),
        });
        let corpus = Corpus {
            schema: 1,
            version: "v1".into(),
            sources: BTreeMap::new(),
            items: vec![item],
            coverage: None,
            subsets: BTreeMap::new(),
        };
        let summary = fetch_corpus(&corpus, directory.path()).await.unwrap();
        assert_eq!(summary.verified, 1);
        assert_eq!(summary.downloaded, 1);
        let resolved = corpus.resolve_references(directory.path()).unwrap();
        assert_eq!(resolved.items[0].reference.segments[0].text, "fetched");
        server.await.unwrap();
    }
}
