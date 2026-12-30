//! Safe extraction of packaged model assets for in-process backends.

use std::path::{Component, Path, PathBuf};

/// Returns a directory containing the unpacked model assets.
///
/// A directory path is used as-is. A file path is treated as a tar archive, extracted
/// next to the archive under a deterministic suffix, and reused once a `.ready` marker
/// exists. Archive entries with absolute or parent paths, links, or non-regular files
/// are rejected.
///
/// # Errors
///
/// Returns a message when the path is missing, the archive is malformed, or an entry is unsafe.
pub fn prepare_model_assets(weights_path: &Path) -> Result<PathBuf, String> {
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
