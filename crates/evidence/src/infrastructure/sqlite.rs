use std::fmt::Display;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, ffi, params};

use crate::application::{EnvironmentStore, EvidenceError};
use crate::domain::environment::{Environment, EnvironmentDraft, EnvironmentKind};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE evidence_environments (
        id                 INTEGER PRIMARY KEY AUTOINCREMENT,
        name               TEXT    NOT NULL COLLATE NOCASE UNIQUE,
        kind               TEXT    NOT NULL,
        ui_url             TEXT,
        api_url            TEXT,
        extra_hosts        TEXT    NOT NULL,
        production_enabled INTEGER NOT NULL
    );
",
    "
    CREATE TABLE evidence_runs (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        ticket      TEXT    NOT NULL,
        environment TEXT    NOT NULL,
        folder      TEXT    NOT NULL,
        started_at  TEXT    NOT NULL,
        finished_at TEXT,
        status      TEXT    NOT NULL,
        parts       TEXT    NOT NULL
    );
    CREATE INDEX evidence_runs_ticket ON evidence_runs (ticket);
",
    "
    CREATE TABLE evidence_flow_plans (
        ticket       TEXT NOT NULL,
        part         TEXT NOT NULL,
        flow         TEXT NOT NULL,
        ac_hash      TEXT NOT NULL,
        status       TEXT NOT NULL,
        generated_at TEXT NOT NULL,
        approved_at  TEXT,
        UNIQUE (ticket, part)
    );
",
    "
    CREATE TABLE evidence_settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
",
];

const COLUMNS: &str = "id, name, kind, ui_url, api_url, extra_hosts, production_enabled";

type EnvironmentRow = (i64, String, String, Option<String>, Option<String>, String, i64);

pub struct SqliteEnvironmentStore {
    conn: Mutex<Connection>,
}

impl SqliteEnvironmentStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EvidenceError> {
        Ok(Self { conn: Mutex::new(open_database(path.as_ref())?) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, EvidenceError> {
        self.conn.lock().map_err(|_| storage("database lock poisoned"))
    }
}

pub(super) fn open_database(path: &Path) -> Result<Connection, EvidenceError> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(storage)?;
    }
    let mut conn = Connection::open(path).map_err(storage)?;
    conn.busy_timeout(BUSY_TIMEOUT).map_err(storage)?;
    conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get::<_, String>(0)).map_err(storage)?;
    conn.pragma_update(None, "synchronous", "NORMAL").map_err(storage)?;
    migrate(&mut conn)?;
    Ok(conn)
}

pub(super) fn storage(err: impl Display) -> EvidenceError {
    EvidenceError::Storage(err.to_string())
}

fn corrupt(id: i64, detail: impl Display) -> EvidenceError {
    storage(format!("corrupt environment row {id}: {detail}"))
}

fn migrate(conn: &mut Connection) -> Result<(), EvidenceError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(storage)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS evidence_schema_version (version INTEGER NOT NULL PRIMARY KEY)")
        .map_err(storage)?;
    let applied: i64 = tx
        .query_row("SELECT COALESCE(MAX(version), 0) FROM evidence_schema_version", [], |row| row.get(0))
        .map_err(storage)?;
    let applied = usize::try_from(applied).map_err(storage)?;
    if applied > MIGRATIONS.len() {
        return Err(storage(format!(
            "evidence schema version {applied} is newer than this qgate supports ({})",
            MIGRATIONS.len()
        )));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(applied) {
        tx.execute_batch(sql).map_err(storage)?;
        tx.execute("INSERT INTO evidence_schema_version (version) VALUES (?1)", [index as i64 + 1]).map_err(storage)?;
    }
    tx.commit().map_err(storage)
}

fn read_row(row: &Row<'_>) -> rusqlite::Result<EnvironmentRow> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
}

fn to_environment(row: EnvironmentRow) -> Result<Environment, EvidenceError> {
    let (id, name, kind, ui_url, api_url, extra_hosts, production_enabled) = row;
    let kind = EnvironmentKind::parse(&kind).ok_or_else(|| corrupt(id, format!("unknown kind '{kind}'")))?;
    let extra_hosts = serde_json::from_str(&extra_hosts).map_err(|err| corrupt(id, err))?;
    let draft =
        EnvironmentDraft { name, kind, ui_url, api_url, extra_hosts, production_enabled: production_enabled != 0 };
    Environment::new(id, draft).map_err(|err| corrupt(id, err))
}

fn hosts_json(environment: &Environment) -> Result<String, EvidenceError> {
    serde_json::to_string(environment.extra_hosts()).map_err(storage)
}

fn write_error(err: rusqlite::Error) -> EvidenceError {
    match err {
        rusqlite::Error::SqliteFailure(failure, _) if failure.extended_code == ffi::SQLITE_CONSTRAINT_UNIQUE => {
            EvidenceError::NameTaken
        }
        other => storage(other),
    }
}

fn require_changed(changed: usize) -> Result<(), EvidenceError> {
    if changed == 0 { Err(EvidenceError::NotFound) } else { Ok(()) }
}

impl EnvironmentStore for SqliteEnvironmentStore {
    fn list(&self) -> Result<Vec<Environment>, EvidenceError> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare(&format!("SELECT {COLUMNS} FROM evidence_environments ORDER BY id")).map_err(storage)?;
        let rows = stmt.query_map([], read_row).map_err(storage)?.collect::<Result<Vec<_>, _>>().map_err(storage)?;
        rows.into_iter().map(to_environment).collect()
    }

    fn get(&self, id: i64) -> Result<Option<Environment>, EvidenceError> {
        let conn = self.lock()?;
        let row = conn
            .query_row(&format!("SELECT {COLUMNS} FROM evidence_environments WHERE id = ?1"), [id], read_row)
            .optional()
            .map_err(storage)?;
        row.map(to_environment).transpose()
    }

    fn insert(&self, environment: &Environment) -> Result<i64, EvidenceError> {
        let conn = self.lock()?;
        let hosts = hosts_json(environment)?;
        conn.execute(
            "INSERT INTO evidence_environments (name, kind, ui_url, api_url, extra_hosts, production_enabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                environment.name(),
                environment.kind().as_str(),
                environment.ui_url(),
                environment.api_url(),
                hosts,
                i64::from(environment.production_enabled())
            ],
        )
        .map_err(write_error)?;
        Ok(conn.last_insert_rowid())
    }

    fn update(&self, environment: &Environment) -> Result<(), EvidenceError> {
        let conn = self.lock()?;
        let hosts = hosts_json(environment)?;
        let changed = conn
            .execute(
                "UPDATE evidence_environments SET name = ?2, kind = ?3, ui_url = ?4, api_url = ?5,
                     extra_hosts = ?6, production_enabled = ?7
                 WHERE id = ?1",
                params![
                    environment.id(),
                    environment.name(),
                    environment.kind().as_str(),
                    environment.ui_url(),
                    environment.api_url(),
                    hosts,
                    i64::from(environment.production_enabled())
                ],
            )
            .map_err(write_error)?;
        require_changed(changed)
    }

    fn delete(&self, id: i64) -> Result<(), EvidenceError> {
        let conn = self.lock()?;
        let changed = conn.execute("DELETE FROM evidence_environments WHERE id = ?1", [id]).map_err(storage)?;
        require_changed(changed)
    }
}

#[cfg(test)]
#[path = "sqlite_tests.rs"]
mod tests;
