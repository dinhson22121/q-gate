use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::sqlite::{open_database, storage};
use crate::application::{EvidenceError, RunStore};
use crate::domain::run::{EvidenceRun, RunRecord, RunStatus, TicketKey};

const COLUMNS: &str = "id, ticket, environment, folder, started_at, finished_at, status, parts";

type RunRow = (i64, String, String, String, String, Option<String>, String, String);

pub struct SqliteRunStore {
    conn: Mutex<Connection>,
}

impl SqliteRunStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EvidenceError> {
        Ok(Self { conn: Mutex::new(open_database(path.as_ref())?) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, EvidenceError> {
        self.conn.lock().map_err(|_| storage("database lock poisoned"))
    }
}

fn read_row(row: &Row<'_>) -> rusqlite::Result<RunRow> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?))
}

fn corrupt(id: i64, detail: impl std::fmt::Display) -> EvidenceError {
    storage(format!("corrupt evidence run {id}: {detail}"))
}

fn parse_time(id: i64, raw: &str) -> Result<DateTime<Utc>, EvidenceError> {
    DateTime::parse_from_rfc3339(raw).map(|time| time.with_timezone(&Utc)).map_err(|err| corrupt(id, err))
}

fn to_run(row: RunRow) -> Result<EvidenceRun, EvidenceError> {
    let (id, ticket, environment, folder, started_at, finished_at, status, parts) = row;
    Ok(EvidenceRun::restore(RunRecord {
        id,
        ticket: TicketKey::parse(&ticket).map_err(|err| corrupt(id, err))?,
        environment,
        folder,
        started_at: parse_time(id, &started_at)?,
        finished_at: finished_at.as_deref().map(|raw| parse_time(id, raw)).transpose()?,
        status: RunStatus::parse(&status).ok_or_else(|| corrupt(id, format!("unknown status '{status}'")))?,
        parts: serde_json::from_str(&parts).map_err(|err| corrupt(id, err))?,
    }))
}

fn parts_json(run: &EvidenceRun) -> Result<String, EvidenceError> {
    serde_json::to_string(run.parts()).map_err(storage)
}

impl RunStore for SqliteRunStore {
    fn insert(&self, run: &EvidenceRun) -> Result<i64, EvidenceError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO evidence_runs (ticket, environment, folder, started_at, finished_at, status, parts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run.ticket().as_str(),
                run.environment(),
                run.folder(),
                run.started_at().to_rfc3339(),
                run.finished_at().map(|time| time.to_rfc3339()),
                run.status().as_str(),
                parts_json(run)?
            ],
        )
        .map_err(storage)?;
        Ok(conn.last_insert_rowid())
    }

    fn save(&self, run: &EvidenceRun) -> Result<(), EvidenceError> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE evidence_runs SET finished_at = ?2, status = ?3, parts = ?4 WHERE id = ?1",
                params![
                    run.id(),
                    run.finished_at().map(|time| time.to_rfc3339()),
                    run.status().as_str(),
                    parts_json(run)?
                ],
            )
            .map_err(storage)?;
        if changed == 0 { Err(EvidenceError::RunNotFound) } else { Ok(()) }
    }

    fn get(&self, id: i64) -> Result<Option<EvidenceRun>, EvidenceError> {
        let conn = self.lock()?;
        let row = conn
            .query_row(&format!("SELECT {COLUMNS} FROM evidence_runs WHERE id = ?1"), [id], read_row)
            .optional()
            .map_err(storage)?;
        row.map(to_run).transpose()
    }

    fn list(&self, limit: usize) -> Result<Vec<EvidenceRun>, EvidenceError> {
        self.list_before(i64::MAX, limit)
    }

    fn list_before(&self, id: i64, limit: usize) -> Result<Vec<EvidenceRun>, EvidenceError> {
        let conn = self.lock()?;
        let limit = i64::try_from(limit).map_err(storage)?;
        let mut stmt = conn
            .prepare(&format!("SELECT {COLUMNS} FROM evidence_runs WHERE id < ?1 ORDER BY id DESC LIMIT ?2"))
            .map_err(storage)?;
        let rows =
            stmt.query_map([id, limit], read_row).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
        rows.into_iter().map(to_run).collect()
    }

    fn delete(&self, id: i64) -> Result<(), EvidenceError> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM evidence_runs WHERE id = ?1", [id]).map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::domain::run::{PartLabel, PartOutcome};

    fn run(minute: u32) -> EvidenceRun {
        let started = Utc.with_ymd_and_hms(2026, 12, 22, 9, minute, 0).unwrap();
        let labels = vec![PartLabel::parse("SHOP-13").unwrap(), PartLabel::E2e];
        EvidenceRun::start(TicketKey::parse("SHOP-12").unwrap(), "Staging", labels, "SHOP-12/f".into(), started)
            .unwrap()
    }

    fn open(dir: &tempfile::TempDir) -> SqliteRunStore {
        SqliteRunStore::open(dir.path().join("data/qgate.db")).unwrap()
    }

    #[test]
    fn a_run_round_trips_through_insert_save_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let id = store.insert(&run(0)).unwrap();
        let saved = store.get(id).unwrap().unwrap();
        assert_eq!(saved, run(0).with_id(id));

        let finished = saved
            .with_outcome(0, PartOutcome::Passed)
            .unwrap()
            .finish(Utc.with_ymd_and_hms(2026, 12, 22, 9, 30, 0).unwrap())
            .unwrap();
        store.save(&finished).unwrap();
        assert_eq!(open(&dir).get(id).unwrap(), Some(finished));
    }

    #[test]
    fn listing_is_newest_first_and_limited() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        for minute in 0..3 {
            store.insert(&run(minute)).unwrap();
        }
        let ids: Vec<i64> = store.list(2).unwrap().iter().map(EvidenceRun::id).collect();
        assert_eq!(ids, [3, 2]);
        let older: Vec<i64> = store.list_before(3, 2).unwrap().iter().map(EvidenceRun::id).collect();
        assert_eq!(older, [2, 1]);
        assert!(store.list_before(1, 2).unwrap().is_empty());
    }

    #[test]
    fn missing_and_corrupt_rows_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        assert_eq!(store.get(1).unwrap(), None);
        assert_eq!(store.save(&run(0).with_id(5)), Err(EvidenceError::RunNotFound));

        let id = store.insert(&run(0)).unwrap();
        store.lock().unwrap().execute("UPDATE evidence_runs SET status = 'odd' WHERE id = ?1", [id]).unwrap();
        let err = store.get(id).unwrap_err();
        assert!(err.to_string().contains("corrupt evidence run"), "{err}");
    }

    #[test]
    fn environments_and_runs_share_one_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qgate.db");
        crate::infrastructure::SqliteEnvironmentStore::open(&path).unwrap();
        let runs = SqliteRunStore::open(&path).unwrap();
        assert!(runs.insert(&run(0)).is_ok());
    }
}
