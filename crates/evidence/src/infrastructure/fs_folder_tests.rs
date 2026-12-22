use super::*;
use crate::domain::artifact::FileKind;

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

fn stored_run(folder: &FsEvidenceFolder, dir: &Path) -> String {
    let run = folder.create_run_dir("SHOP-12/files").unwrap();
    let output = tempfile::tempdir().unwrap();
    fs::write(output.path().join("01-open.png"), b"png").unwrap();
    fs::write(output.path().join("02-api.json"), b"{}").unwrap();
    fs::write(output.path().join("video.webm"), b"video").unwrap();
    fs::write(output.path().join("trace.zip"), b"zip").unwrap();
    fs::write(output.path().join("notes.txt"), b"skipped").unwrap();
    folder.store_part(&run, "SHOP-13", output.path()).unwrap();
    assert!(dir.join(&run).is_dir());
    run
}

fn name(raw: &str) -> FileName {
    FileName::parse(raw).unwrap()
}

#[test]
fn a_part_lists_only_allowlisted_regular_files_in_name_order() {
    let (dir, folder) = folder();
    let run = stored_run(&folder, dir.path());
    fs::write(dir.path().join(&run).join("SHOP-13").join(".hidden.png"), b"skipped").unwrap();

    let files = folder.list_part_files(&run, "SHOP-13").unwrap();

    let names: Vec<_> = files.iter().map(|file| (file.name.as_str(), file.kind, file.size)).collect();
    assert_eq!(
        names,
        [
            ("01-open.png", FileKind::Png, 3),
            ("02-api.json", FileKind::Json, 2),
            ("trace.zip", FileKind::Zip, 3),
            ("video.webm", FileKind::Webm, 5),
        ]
    );
}

#[test]
fn a_part_without_files_lists_nothing() {
    let (dir, folder) = folder();
    let run = stored_run(&folder, dir.path());
    assert!(folder.list_part_files(&run, "E2E").unwrap().is_empty());
    assert!(folder.list_part_files("SHOP-12/absent", "SHOP-13").unwrap().is_empty());
    assert!(folder.list_part_files("../escape", "SHOP-13").is_err());
}

#[test]
fn an_allowed_file_opens_with_its_kind_and_size() {
    let (dir, folder) = folder();
    let run = stored_run(&folder, dir.path());

    let opened = folder.open_file(&run, "SHOP-13", &name("video.webm")).unwrap();

    assert_eq!((opened.kind, opened.size), (FileKind::Webm, 5));
    let mut content = String::new();
    std::io::Read::read_to_string(&mut opened.file.try_clone().unwrap(), &mut content).unwrap();
    assert_eq!(content, "video");
}

#[test]
fn a_missing_file_or_part_is_not_found() {
    let (dir, folder) = folder();
    let run = stored_run(&folder, dir.path());
    assert!(matches!(folder.open_file(&run, "SHOP-13", &name("absent.png")), Err(EvidenceError::FileNotFound)));
    assert!(matches!(folder.open_file(&run, "E2E", &name("01-open.png")), Err(EvidenceError::FileNotFound)));
}

#[test]
fn paths_that_leave_the_run_are_refused_when_opening() {
    let (dir, folder) = folder();
    let run = stored_run(&folder, dir.path());
    fs::write(dir.path().join("secret.png"), b"outside").unwrap();
    for part in ["..", "../SHOP-13", "/etc"] {
        assert!(folder.open_file(&run, part, &name("01-open.png")).is_err(), "{part}");
    }
    assert!(FileName::parse("../../secret.png").is_none(), "a traversal name never becomes a FileName");
}

#[cfg(unix)]
#[test]
fn symlinked_files_and_parts_are_not_served() {
    let (dir, folder) = folder();
    let run = stored_run(&folder, dir.path());
    let part = dir.path().join(&run).join("SHOP-13");
    fs::write(dir.path().join("outside.png"), b"outside").unwrap();
    std::os::unix::fs::symlink(dir.path().join("outside.png"), part.join("linked.png")).unwrap();
    std::os::unix::fs::symlink(dir.path(), dir.path().join(&run).join("LINKED")).unwrap();

    assert!(matches!(folder.open_file(&run, "SHOP-13", &name("linked.png")), Err(EvidenceError::InvalidFile(_))));
    assert!(folder.list_part_files(&run, "SHOP-13").unwrap().iter().all(|file| file.name != "linked.png"));
    assert!(folder.list_part_files(&run, "LINKED").unwrap().is_empty());
}

#[test]
fn a_directory_named_like_a_file_is_not_served() {
    let (dir, folder) = folder();
    let run = stored_run(&folder, dir.path());
    fs::create_dir(dir.path().join(&run).join("SHOP-13").join("dir.png")).unwrap();
    assert!(matches!(folder.open_file(&run, "SHOP-13", &name("dir.png")), Err(EvidenceError::InvalidFile(_))));
    assert!(folder.list_part_files(&run, "SHOP-13").unwrap().iter().all(|file| file.name != "dir.png"));
}
