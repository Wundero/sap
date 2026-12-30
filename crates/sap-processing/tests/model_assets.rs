use std::path::Path;

use sap_processing::prepare_model_assets;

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
    write_tar(&archive, &[("pack.tzf", b"weights"), ("vad.onnx", b"vad")]);
    let extracted = prepare_model_assets(&archive).unwrap();
    assert_eq!(
        std::fs::read(extracted.join("pack.tzf")).unwrap(),
        b"weights"
    );
    std::fs::write(extracted.join(".ready"), b"stale").unwrap();
    assert_eq!(prepare_model_assets(&archive).unwrap(), extracted);
}

#[test]
fn rejects_path_traversal_and_symlink_entries() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("evil.tar");
    {
        let file = std::fs::File::create(&archive).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        let bytes = header.as_mut_bytes();
        let name = b"../escape";
        bytes[..name.len()].copy_from_slice(name);
        bytes[148..156].fill(b' ');
        header.set_cksum();
        builder.append(&header, &b"x"[..]).unwrap();
        builder.finish().unwrap();
    }
    let error = prepare_model_assets(&archive).unwrap_err();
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
    let error = prepare_model_assets(&link_archive).unwrap_err();
    assert!(error.contains("non-regular"), "{error}");
}

#[test]
fn accepts_existing_directory_as_assets() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(prepare_model_assets(dir.path()).unwrap(), dir.path());
}
