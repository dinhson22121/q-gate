use chrono::{DateTime, Utc};
use rusqlite::params;

use super::sqlite_store::{SqliteEvalStore, storage};
use crate::eval::application::{AutoImportLedger, EvalError};

impl AutoImportLedger for SqliteEvalStore {
    fn is_recorded(&self, run_id: i64) -> Result<bool, EvalError> {
        self.conn()
            .query_row("SELECT EXISTS(SELECT 1 FROM eval_auto_imports WHERE run_id = ?1)", [run_id], |row| row.get(0))
            .map_err(storage)
    }

    fn record(&self, run_id: i64, case_id: &str, at: DateTime<Utc>) -> Result<(), EvalError> {
        self.conn()
            .execute(
                "INSERT OR IGNORE INTO eval_auto_imports (run_id, case_id, recorded_at) VALUES (?1, ?2, ?3)",
                params![run_id, case_id, at.to_rfc3339()],
            )
            .map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::application::EvalStore;
    use crate::eval::application::test_support::sample_run;
    use chrono::TimeZone;

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 29, 9, 0, 0).unwrap()
    }

    fn store_at(path: &std::path::Path) -> SqliteEvalStore {
        SqliteEvalStore::open(path).unwrap()
    }

    fn recorded_case_id(store: &SqliteEvalStore, run_id: i64) -> String {
        store
            .conn()
            .query_row("SELECT case_id FROM eval_auto_imports WHERE run_id = ?1", [run_id], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn an_unrecorded_run_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_at(&dir.path().join("qgate.db"));

        assert!(!store.is_recorded(7).unwrap());
    }

    #[test]
    fn a_recorded_run_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_at(&dir.path().join("qgate.db"));

        store.record(7, "auto-7", at()).unwrap();

        assert!(store.is_recorded(7).unwrap());
        assert!(!store.is_recorded(8).unwrap());
    }

    #[test]
    fn recording_twice_keeps_the_first_case_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_at(&dir.path().join("qgate.db"));

        store.record(7, "first", at()).unwrap();
        store.record(7, "second", at()).unwrap();

        assert_eq!(recorded_case_id(&store, 7), "first");
    }

    #[test]
    fn records_survive_reopening_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qgate.db");
        store_at(&path).record(7, "auto-7", at()).unwrap();

        let reopened = store_at(&path);

        assert!(reopened.is_recorded(7).unwrap());
        assert_eq!(recorded_case_id(&reopened, 7), "auto-7");
    }

    #[test]
    fn the_ledger_shares_the_database_with_eval_runs() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_at(&dir.path().join("qgate.db"));
        let id = store.save(&sample_run(&[true])).unwrap();

        store.record(id, "auto", at()).unwrap();

        assert!(store.is_recorded(id).unwrap());
        assert!(store.get(id).unwrap().is_some());
    }
}
