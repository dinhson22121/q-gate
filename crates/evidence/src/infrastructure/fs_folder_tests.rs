use super::*;

fn folder() -> (tempfile::TempDir, FsEvidenceFolder) {
    let dir = tempfile::tempdir().unwrap();
    let folder = FsEvidenceFolder::new(dir.path(), Some("/home/me/.qgate/evidence".into()));
    (dir, folder)
}

#[test]
fn status_tells_missing_from_ready() {
    let (dir, ready) = folder();
    assert_eq!(ready.status(), StorageStatus::Ready);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "the write probe is removed");
    assert_eq!(FsEvidenceFolder::new(dir.path().join("absent"), None).status(), StorageStatus::Missing);
    assert_eq!(ready.host_path().as_deref(), Some("/home/me/.qgate/evidence"));
    assert_eq!(FsEvidenceFolder::new(dir.path(), Some(" ".into())).host_path(), None);
}

#[cfg(unix)]
#[test]
fn a_read_only_folder_is_not_writable() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, folder) = folder();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let probe_allowed = fs::File::create(dir.path().join("root-check")).is_ok();
    if !probe_allowed {
        assert_eq!(folder.status(), StorageStatus::NotWritable);
    }
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn run_folders_are_created_with_a_number_when_the_name_is_taken() {
    let (dir, folder) = folder();
    assert_eq!(folder.create_run_dir("SHOP-12/2026-12-22_0905_dev").unwrap(), "SHOP-12/2026-12-22_0905_dev");
    assert_eq!(folder.create_run_dir("SHOP-12/2026-12-22_0905_dev").unwrap(), "SHOP-12/2026-12-22_0905_dev_2");
    assert!(dir.path().join("SHOP-12/2026-12-22_0905_dev_2").is_dir());
}

#[test]
fn paths_that_leave_the_root_are_refused() {
    let (_dir, folder) = folder();
    for bad in ["../escape", "/etc", "a/../../b", ""] {
        assert!(matches!(folder.create_run_dir(bad), Err(EvidenceError::Storage(_))), "{bad}");
        assert!(folder.write_summary(bad, b"{}").is_err(), "{bad}");
    }
}

#[test]
fn a_part_copies_the_runner_output_into_its_own_folder() {
    let (dir, folder) = folder();
    let run = folder.create_run_dir("SHOP-12/run").unwrap();
    let output = tempfile::tempdir().unwrap();
    fs::write(output.path().join("video.webm"), b"video").unwrap();
    fs::create_dir(output.path().join("shots")).unwrap();
    fs::write(output.path().join("shots/01-open.png"), b"png").unwrap();

    folder.store_part(&run, "SHOP-13", output.path()).unwrap();

    let part = dir.path().join("SHOP-12/run/SHOP-13");
    assert_eq!(fs::read(part.join("video.webm")).unwrap(), b"video");
    assert_eq!(fs::read(part.join("shots/01-open.png")).unwrap(), b"png");
    assert!(folder.store_part(&run, "SHOP-13", output.path()).is_err(), "a part is stored once");
}

#[cfg(unix)]
#[test]
fn symlinks_in_the_output_are_refused() {
    let (_dir, folder) = folder();
    let run = folder.create_run_dir("SHOP-12/run").unwrap();
    let output = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/etc/passwd", output.path().join("passwd")).unwrap();
    let err = folder.store_part(&run, "E2E", output.path()).unwrap_err();
    assert!(err.to_string().contains("not a regular file"), "{err}");
}

#[test]
fn the_summary_is_replaced_whole() {
    let (dir, folder) = folder();
    let run = folder.create_run_dir("SHOP-12/run").unwrap();
    folder.write_summary(&run, br#"{"status":"running"}"#).unwrap();
    folder.write_summary(&run, br#"{"status":"passed"}"#).unwrap();
    let written = fs::read_to_string(dir.path().join("SHOP-12/run/summary.json")).unwrap();
    assert_eq!(written, r#"{"status":"passed"}"#);
    assert!(!dir.path().join("SHOP-12/run").join(SUMMARY_TEMP).exists());
}
