//! Safe extraction of packaged model assets for in-process backends.

use std::path::{Component, Path, PathBuf};

/// Returns a directory containing the unpacked model assets.
///
/// A directory path is used as-is. A file path is treated as a tar archive, extracted
/// next to the archive under a deterministic suffix, and reused once a `.ready` marker
/// exists. Archive entries with absolute or parent paths, links, or non-regular files
/// are rejected.
pub(crate) fn prepare_assets(weights_path: &Path) -> Result<PathBuf, String> {
    if weights_path.is_dir() {
        return Ok(weights_path.to_path_buf());
    }
    if !weights_path.is_file() {
        return Err(format!(
            "model weights path {} does not exist",
            weights_path.display()
        ));
    }
    let parent = weights_path
        .parent()
        .ok_or_else(|| "model weights path has no parent directory".to_owned())?;
    let file_name = weights_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "model weights path has an invalid file name".to_owned())?;
    let target = parent.join(format!(".{file_name}.assets"));
    let ready = target.join(".ready");
    if ready.is_file() {
        return Ok(target);
    }
    let temporary = parent.join(format!(
        ".{file_name}.extract-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let result = extract_tar(weights_path, &temporary).and_then(|()| {
        std::fs::write(temporary.join(".ready"), b"ok").map_err(|error| error.to_string())?;
        match std::fs::rename(&temporary, &target) {
            Ok(()) => Ok(target.clone()),
            Err(error) => {
                // Another process may have completed the same extraction first.
                if ready.is_file() {
                    let _ = std::fs::remove_dir_all(&temporary);
                    Ok(target.clone())
                } else {
                    Err(format!(
                        "cannot publish extracted model assets at {}: {error}",
                        target.display()
                    ))
                }
            }
        }
    });
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&temporary);
    }
    result
}

fn extract_tar(archive: &Path, destination: &Path) -> Result<(), String> {
    std::fs::create_dir_all(destination).map_err(|error| {
        format!(
            "cannot create model asset directory {}: {error}",
            destination.display()
        )
    })?;
    let file = std::fs::File::open(archive)
        .map_err(|error| format!("cannot open model archive: {error}"))?;
    let mut tar = tar::Archive::new(file);
    let entries = tar
        .entries()
        .map_err(|error| format!("cannot read model archive: {error}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("invalid model archive entry: {error}"))?;
        let relative = entry
            .path()
            .map_err(|error| format!("invalid model archive path: {error}"))?
            .into_owned();
        let safe = relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
            && relative.components().next().is_some();
        if !safe {
            return Err(format!(
                "model archive contains unsafe path '{}'",
                relative.display()
            ));
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(format!(
                "model archive contains non-regular entry '{}'",
                relative.display()
            ));
        }
        let output = destination.join(&relative);
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "cannot create model asset directory {}: {error}",
                    parent.display()
                )
            })?;
        }
        let mut file = std::fs::File::create(&output).map_err(|error| {
            format!(
                "cannot create extracted model asset {}: {error}",
                output.display()
            )
        })?;
        std::io::copy(&mut entry, &mut file)
            .map_err(|error| format!("cannot extract model asset {}: {error}", output.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tar(path: &Path, entries: &[(&str, &[u8])]) {
        let file = std::fs::File::create(path).unwrap();
        let mut builder = tar::Builder::new(file);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *data).unwrap();
        }
        builder.finish().unwrap();
    }

    #[test]
    fn extracts_archive_once_and_reuses_ready_directory() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("model.tar");
        write_tar(
            &archive,
            &[
                ("config.json", b"{}"),
                ("tokenizer.json", b"{}"),
                ("model.safetensors", b"weights"),
            ],
        );
        let extracted = prepare_assets(&archive).unwrap();
        assert!(extracted.join("model.safetensors").is_file());
        std::fs::write(extracted.join(".ready"), b"stale").unwrap();
        // Marker reuse returns the same directory without re-extracting.
        assert_eq!(prepare_assets(&archive).unwrap(), extracted);
    }

    fn write_unsafe_tar(path: &Path, name: &str) {
        let file = std::fs::File::create(path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        let bytes = header.as_mut_bytes();
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        bytes[148..156].fill(b' ');
        header.set_cksum();
        builder.append(&header, &b"x"[..]).unwrap();
        builder.finish().unwrap();
    }

    #[test]
    fn rejects_path_traversal_and_symlink_entries() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("evil.tar");
        write_unsafe_tar(&archive, "../escape");
        let error = prepare_assets(&archive).unwrap_err();
        assert!(
            error.contains("unsafe path") || error.contains("invalid model archive path"),
            "{error}"
        );
        assert!(!dir.path().join("escape").exists());

        let link_archive = dir.path().join("link.tar");
        {
            let file = std::fs::File::create(&link_archive).unwrap();
            let mut builder = tar::Builder::new(file);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_link_name("/etc/passwd").unwrap();
            header.set_cksum();
            builder
                .append_data(&mut header, "link", std::io::empty())
                .unwrap();
            builder.finish().unwrap();
        }
        let error = prepare_assets(&link_archive).unwrap_err();
        assert!(error.contains("non-regular"), "{error}");
    }

    #[test]
    fn accepts_existing_directory_as_assets() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(prepare_assets(dir.path()).unwrap(), dir.path());
    }
}
