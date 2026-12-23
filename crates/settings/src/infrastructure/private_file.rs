use std::io;
use std::path::Path;

#[cfg(unix)]
const FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const SQLITE_SUFFIXES: [&str; 3] = ["", "-wal", "-shm"];

#[cfg(unix)]
pub fn make_database_private(path: &Path) -> io::Result<()> {
    use std::fs::{OpenOptions, Permissions, set_permissions};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    // Opening and closing a database that SQLite already uses would drop its POSIX locks.
    match OpenOptions::new().write(true).create_new(true).mode(FILE_MODE).open(path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    for suffix in SQLITE_SUFFIXES {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        match set_permissions(&file, Permissions::from_mode(FILE_MODE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn make_database_private(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::infrastructure::{SqliteKeyRing, SqliteServerConfigStore};

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_new_database_and_its_side_files_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qgate.db");
        let _settings = SqliteServerConfigStore::open(&path).unwrap();
        let _keys = SqliteKeyRing::open(&path).unwrap();
        for name in ["qgate.db", "qgate.db-wal", "qgate.db-shm"] {
            assert_eq!(mode(&dir.path().join(name)), 0o600, "{name}");
        }
    }

    #[test]
    fn an_existing_readable_database_is_tightened_and_keeps_its_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qgate.db");
        let first = SqliteKeyRing::open(&path).unwrap();
        let wal = dir.path().join("qgate.db-wal");
        fs::write(&wal, "").unwrap();
        for file in [&path, &wal] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        }

        make_database_private(&path).unwrap();

        assert_eq!((mode(&path), mode(&wal)), (0o600, 0o600));
        drop(first);
        assert!(SqliteKeyRing::open(&path).is_ok());
    }
}
