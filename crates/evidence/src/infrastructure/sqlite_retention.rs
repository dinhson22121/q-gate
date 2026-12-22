use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params};

use super::sqlite::{open_database, storage};
use crate::application::retention::DEFAULT_RETENTION_DAYS;
use crate::application::{EvidenceError, RetentionStore};

const RETENTION_KEY: &str = "retention_days";

pub struct SqliteRetentionStore {
    conn: Mutex<Connection>,
}

impl SqliteRetentionStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EvidenceError> {
        Ok(Self { conn: Mutex::new(open_database(path.as_ref())?) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, EvidenceError> {
        self.conn.lock().map_err(|_| storage("database lock poisoned"))
    }
}

impl RetentionStore for SqliteRetentionStore {
    fn get_days(&self) -> Result<u32, EvidenceError> {
        let conn = self.lock()?;
        let value: Option<String> = conn
            .query_row("SELECT value FROM evidence_settings WHERE key = ?1", params![RETENTION_KEY], |r| r.get(0))
            .optional()
            .map_err(storage)?;
        match value {
            Some(raw) => raw.parse::<u32>().map_err(|e| storage(format!("corrupt retention_days '{raw}': {e}"))),
            None => Ok(DEFAULT_RETENTION_DAYS),
        }
    }

    fn set_days(&self, days: u32) -> Result<(), EvidenceError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO evidence_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![RETENTION_KEY, days.to_string()],
        )
        .map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_30_and_persists_updates() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteRetentionStore::open(dir.path().join("qgate.db")).unwrap();
        assert_eq!(store.get_days().unwrap(), 30);
        store.set_days(14).unwrap();
        assert_eq!(store.get_days().unwrap(), 14);
        store.set_days(0).unwrap();
        assert_eq!(store.get_days().unwrap(), 0);
    }
}
