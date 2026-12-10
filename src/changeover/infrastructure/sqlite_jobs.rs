use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::changeover::application::{ChangeError, JobStore};
use crate::changeover::domain::{Job, JobKind, JobStatus};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const COLUMNS: &str = "id, kind, status, requested_by, label, payload, confirm_loosening, confirm_checks, created_at, \
                       deadline_at, finished_at, reason, applied_version";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS changeover_jobs (
        id                INTEGER PRIMARY KEY AUTOINCREMENT,
        kind              TEXT    NOT NULL,
        status            TEXT    NOT NULL,
        requested_by      TEXT    NOT NULL,
        label             TEXT    NOT NULL,
        payload           TEXT    NOT NULL,
        confirm_loosening INTEGER NOT NULL,
        confirm_checks    INTEGER NOT NULL DEFAULT 0,
        created_at        INTEGER NOT NULL,
        deadline_at       INTEGER NOT NULL,
        finished_at       INTEGER,
        reason            TEXT,
        applied_version   INTEGER
    );
    CREATE UNIQUE INDEX IF NOT EXISTS changeover_one_active
        ON changeover_jobs ((1)) WHERE status IN ('pending', 'applying');
";

pub struct SqliteJobStore {
    conn: Mutex<Connection>,
}

fn storage(err: impl std::fmt::Display) -> ChangeError {
    ChangeError::Storage(format!("changes database: {err}"))
}

impl SqliteJobStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ChangeError> {
        let path = path.as_ref();
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(storage)?;
        }
        let conn = Connection::open(path).map_err(storage)?;
        conn.busy_timeout(BUSY_TIMEOUT).map_err(storage)?;
        conn.execute_batch(SCHEMA).map_err(storage)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, ChangeError> {
        self.conn.lock().map_err(|_| storage("lock poisoned"))
    }

    fn query_one(&self, sql: &str, args: impl rusqlite::Params) -> Result<Option<Job>, ChangeError> {
        let conn = self.lock()?;
        conn.query_row(sql, args, read_job).optional().map_err(storage)
    }
}

fn read_job(row: &Row<'_>) -> rusqlite::Result<Job> {
    let kind: String = row.get(1)?;
    let status: String = row.get(2)?;
    let corrupt = |what: &str, value: &str| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            format!("unknown {what} '{value}'").into(),
        )
    };
    Ok(Job {
        id: row.get(0)?,
        kind: JobKind::parse(&kind).ok_or_else(|| corrupt("kind", &kind))?,
        status: JobStatus::parse(&status).ok_or_else(|| corrupt("status", &status))?,
        requested_by: row.get(3)?,
        label: row.get(4)?,
        payload: row.get(5)?,
        confirm_loosening: row.get::<_, i64>(6)? != 0,
        confirm_checks: row.get::<_, i64>(7)? != 0,
        created_at: row.get(8)?,
        deadline_at: row.get(9)?,
        finished_at: row.get(10)?,
        reason: row.get(11)?,
        applied_version: row.get(12)?,
    })
}

impl JobStore for SqliteJobStore {
    fn insert(&self, job: &Job) -> Result<i64, ChangeError> {
        let conn = self.lock()?;
        let inserted = conn.execute(
            "INSERT INTO changeover_jobs (kind, status, requested_by, label, payload, confirm_loosening, \
             confirm_checks, created_at, deadline_at, finished_at, reason, applied_version) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                job.kind.as_str(),
                job.status.as_str(),
                job.requested_by,
                job.label,
                job.payload,
                i64::from(job.confirm_loosening),
                i64::from(job.confirm_checks),
                job.created_at,
                job.deadline_at,
                job.finished_at,
                job.reason,
                job.applied_version
            ],
        );
        match inserted {
            Ok(_) => Ok(conn.last_insert_rowid()),
            Err(rusqlite::Error::SqliteFailure(code, _)) if code.code == rusqlite::ErrorCode::ConstraintViolation => {
                Err(ChangeError::Busy("another change is already pending".into()))
            }
            Err(other) => Err(storage(other)),
        }
    }

    fn transition(&self, job: &Job, expected: JobStatus) -> Result<bool, ChangeError> {
        let changed = self
            .lock()?
            .execute(
                "UPDATE changeover_jobs SET status = ?2, finished_at = ?3, reason = ?4, applied_version = ?5, \
                 payload = CASE WHEN ?2 IN ('succeeded', 'failed', 'cancelled') THEN '' ELSE payload END \
                 WHERE id = ?1 AND status = ?6",
                params![
                    job.id,
                    job.status.as_str(),
                    job.finished_at,
                    job.reason,
                    job.applied_version,
                    expected.as_str()
                ],
            )
            .map_err(storage)?;
        Ok(changed == 1)
    }

    fn active(&self) -> Result<Option<Job>, ChangeError> {
        self.query_one(
            &format!("SELECT {COLUMNS} FROM changeover_jobs WHERE status IN ('pending', 'applying') LIMIT 1"),
            [],
        )
    }

    fn latest(&self) -> Result<Option<Job>, ChangeError> {
        self.query_one(&format!("SELECT {COLUMNS} FROM changeover_jobs ORDER BY id DESC LIMIT 1"), [])
    }

    fn last_finished(&self, kind: JobKind) -> Result<Option<Job>, ChangeError> {
        self.query_one(
            &format!(
                "SELECT {COLUMNS} FROM changeover_jobs WHERE kind = ?1 AND status NOT IN ('pending', 'applying') \
                 ORDER BY id DESC LIMIT 1"
            ),
            [kind.as_str()],
        )
    }

    fn recent(&self, limit: u32) -> Result<Vec<Job>, ChangeError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!("SELECT {COLUMNS} FROM changeover_jobs ORDER BY id DESC LIMIT ?1"))
            .map_err(storage)?;
        let rows = stmt.query_map([limit], read_job).map_err(storage)?;
        rows.map(|r| r.map_err(storage)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> (tempfile::TempDir, SqliteJobStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteJobStore::open(dir.path().join("data").join("qgate.db")).unwrap();
        (dir, store)
    }

    fn job(kind: JobKind) -> Job {
        Job::pending(kind, "settings-page", "team.json", "{\"a\":1}".into(), 1_000, 600)
    }

    #[test]
    fn a_pending_job_survives_reopening_the_database() {
        let (dir, store) = open();
        let id = store.insert(&Job { confirm_loosening: true, confirm_checks: true, ..job(JobKind::Import) }).unwrap();
        drop(store);
        let reopened = SqliteJobStore::open(dir.path().join("data").join("qgate.db")).unwrap();
        let active = reopened.active().unwrap().unwrap();
        assert_eq!((active.id, active.status, active.payload.as_str()), (id, JobStatus::Pending, "{\"a\":1}"));
        assert!(active.confirm_loosening && active.confirm_checks);
    }

    #[test]
    fn the_database_itself_refuses_a_second_active_job() {
        let (_dir, store) = open();
        store.insert(&job(JobKind::Import)).unwrap();
        assert!(matches!(store.insert(&job(JobKind::Restart)), Err(ChangeError::Busy(_))));
    }

    #[test]
    fn updates_finish_a_job_and_free_the_slot() {
        let (_dir, store) = open();
        let id = store.insert(&job(JobKind::Import)).unwrap();
        let mut active = store.active().unwrap().unwrap();
        active.start_applying().unwrap();
        active.succeed(1_050, Some(4)).unwrap();
        assert!(store.transition(&active, JobStatus::Pending).unwrap());
        assert_eq!(store.active().unwrap(), None);
        let done = store.latest().unwrap().unwrap();
        assert_eq!(
            (done.id, done.status, done.applied_version, done.finished_at),
            (id, JobStatus::Succeeded, Some(4), Some(1_050))
        );
        assert_eq!(store.last_finished(JobKind::Import).unwrap().unwrap().id, id);
        assert_eq!(store.last_finished(JobKind::Restart).unwrap(), None);
        store.insert(&job(JobKind::Restart)).unwrap();
        assert_eq!(
            store.recent(10).unwrap().iter().map(|j| j.kind).collect::<Vec<_>>(),
            [JobKind::Restart, JobKind::Import]
        );
    }

    #[test]
    fn a_transition_only_applies_from_the_expected_status() {
        let (_dir, store) = open();
        store.insert(&job(JobKind::Import)).unwrap();
        let mut cancelled = store.active().unwrap().unwrap();
        cancelled.cancel(1_010).unwrap();
        let mut applying = store.active().unwrap().unwrap();
        applying.start_applying().unwrap();
        assert!(store.transition(&applying, JobStatus::Pending).unwrap());
        assert!(!store.transition(&cancelled, JobStatus::Pending).unwrap(), "lost the race");
        assert_eq!(store.active().unwrap().unwrap().status, JobStatus::Applying);
    }

    #[test]
    fn the_payload_is_wiped_once_a_job_is_terminal() {
        let (_dir, store) = open();
        store.insert(&job(JobKind::Import)).unwrap();
        let mut active = store.active().unwrap().unwrap();
        active.start_applying().unwrap();
        assert!(store.transition(&active, JobStatus::Pending).unwrap());
        assert_eq!(store.active().unwrap().unwrap().payload, "{\"a\":1}", "kept while applying");
        active.succeed(1_050, None).unwrap();
        assert!(store.transition(&active, JobStatus::Applying).unwrap());
        assert_eq!(store.latest().unwrap().unwrap().payload, "");
    }

    #[test]
    fn unknown_stored_values_are_errors() {
        let (_dir, store) = open();
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO changeover_jobs (kind, status, requested_by, label, payload, confirm_loosening, \
                 created_at, deadline_at) VALUES ('nope', 'pending', 'x', 'x', '', 0, 1, 2)",
                [],
            )
            .unwrap();
        assert!(matches!(store.active(), Err(ChangeError::Storage(_))));
    }
}
