use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::application::{ConventionsError, RuleDecision, RulebookStore, SharedRule};
use crate::domain::global::GlobalRules;
use crate::domain::rulebook::{RuleStatus, Rulebook};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE rulebooks (
        repo          TEXT    NOT NULL PRIMARY KEY,
        fingerprint   TEXT    NOT NULL,
        created_at    TEXT    NOT NULL,
        rulebook_json TEXT    NOT NULL
    );
    CREATE TABLE rule_decisions (
        repo             TEXT NOT NULL,
        normalized_title TEXT NOT NULL,
        status           TEXT NOT NULL,
        decided_at       TEXT NOT NULL,
        PRIMARY KEY (repo, normalized_title)
    );
",
    "
    CREATE TABLE global_rules (
        id         INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
        rules_json TEXT    NOT NULL
    );
    CREATE TABLE global_rules_turned_off (
        repo    TEXT NOT NULL,
        rule_id TEXT NOT NULL,
        PRIMARY KEY (repo, rule_id)
    );
",
];

fn storage(err: impl std::fmt::Display) -> ConventionsError {
    ConventionsError::Storage(err.to_string())
}

pub struct SqliteRulebookStore {
    conn: Mutex<Connection>,
}

impl SqliteRulebookStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ConventionsError> {
        let path = path.as_ref();
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(storage)?;
        }
        let mut conn = Connection::open(path).map_err(storage)?;
        conn.busy_timeout(BUSY_TIMEOUT).map_err(storage)?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get::<_, String>(0)).map_err(storage)?;
        conn.pragma_update(None, "synchronous", "NORMAL").map_err(storage)?;
        migrate(&mut conn)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, ConventionsError> {
        self.conn.lock().map_err(|_| ConventionsError::Storage("database lock poisoned".into()))
    }
}

fn current_version(conn: &Connection) -> Result<usize, ConventionsError> {
    conn.query_row("SELECT COALESCE(MAX(version), 0) FROM conventions_schema_version", [], |r| r.get::<_, i64>(0))
        .map(|v| v as usize)
        .map_err(storage)
}

fn migrate(conn: &mut Connection) -> Result<(), ConventionsError> {
    let tx = conn.transaction().map_err(storage)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS conventions_schema_version (version INTEGER NOT NULL PRIMARY KEY)")
        .map_err(storage)?;
    let applied = current_version(&tx)?;
    if applied > MIGRATIONS.len() {
        return Err(ConventionsError::Storage(format!(
            "conventions schema version {applied} is newer than this qgate supports ({})",
            MIGRATIONS.len()
        )));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(applied) {
        tx.execute_batch(sql).map_err(storage)?;
        tx.execute("INSERT INTO conventions_schema_version (version) VALUES (?1)", [index as i64 + 1])
            .map_err(storage)?;
    }
    tx.commit().map_err(storage)
}

fn upsert_rulebook(conn: &Connection, rulebook: &Rulebook) -> Result<(), ConventionsError> {
    let json = serde_json::to_string(rulebook).map_err(storage)?;
    conn.execute(
        "INSERT INTO rulebooks (repo, fingerprint, created_at, rulebook_json) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(repo) DO UPDATE SET fingerprint = excluded.fingerprint, created_at = excluded.created_at,
                                         rulebook_json = excluded.rulebook_json",
        params![rulebook.repo, rulebook.fingerprint, rulebook.created_at.to_rfc3339(), json],
    )
    .map_err(storage)?;
    Ok(())
}

fn upsert_decision(conn: &Connection, repo: &str, decision: &RuleDecision) -> Result<(), ConventionsError> {
    conn.execute(
        "INSERT INTO rule_decisions (repo, normalized_title, status, decided_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(repo, normalized_title) DO UPDATE SET status = excluded.status, decided_at = excluded.decided_at",
        params![repo, decision.normalized_title, decision.status.as_str(), decision.decided_at.to_rfc3339()],
    )
    .map_err(storage)?;
    Ok(())
}

fn write_global_rules(conn: &Connection, rules: &GlobalRules) -> Result<(), ConventionsError> {
    let json = serde_json::to_string(rules).map_err(storage)?;
    for removed in read_global_rules(conn)?.rules.iter().filter(|r| rules.rule(&r.id).is_none()) {
        conn.execute("DELETE FROM global_rules_turned_off WHERE rule_id = ?1", [&removed.id]).map_err(storage)?;
    }
    conn.execute(
        "INSERT INTO global_rules (id, rules_json) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET rules_json = excluded.rules_json",
        [json],
    )
    .map_err(storage)?;
    Ok(())
}

fn write_turned_off(conn: &Connection, repo: &str, rule_id: &str, off: bool) -> Result<(), ConventionsError> {
    let sql = if off {
        "INSERT OR IGNORE INTO global_rules_turned_off (repo, rule_id) VALUES (?1, ?2)"
    } else {
        "DELETE FROM global_rules_turned_off WHERE repo = ?1 AND rule_id = ?2"
    };
    conn.execute(sql, params![repo, rule_id]).map_err(storage)?;
    Ok(())
}

fn read_global_rules(conn: &Connection) -> Result<GlobalRules, ConventionsError> {
    let json: Option<String> = conn
        .query_row("SELECT rules_json FROM global_rules WHERE id = 1", [], |r| r.get(0))
        .optional()
        .map_err(storage)?;
    json.map_or_else(
        || Ok(GlobalRules::default()),
        |j| serde_json::from_str(&j).map_err(|e| storage(format!("stored global rules are unreadable: {e}"))),
    )
}

impl RulebookStore for SqliteRulebookStore {
    fn load(&self, repo: &str) -> Result<Option<Rulebook>, ConventionsError> {
        let conn = self.lock()?;
        let json: Option<String> = conn
            .query_row("SELECT rulebook_json FROM rulebooks WHERE repo = ?1", [repo], |r| r.get(0))
            .optional()
            .map_err(storage)?;
        json.map(|j| serde_json::from_str(&j).map_err(|e| storage(format!("stored rulebook is unreadable: {e}"))))
            .transpose()
    }

    fn save(&self, rulebook: &Rulebook) -> Result<(), ConventionsError> {
        upsert_rulebook(&*self.lock()?, rulebook)
    }

    fn save_with_decisions(&self, rulebook: &Rulebook, decisions: &[RuleDecision]) -> Result<(), ConventionsError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(storage)?;
        upsert_rulebook(&tx, rulebook)?;
        for decision in decisions {
            upsert_decision(&tx, &rulebook.repo, decision)?;
        }
        tx.commit().map_err(storage)
    }

    fn decisions(&self, repo: &str) -> Result<HashMap<String, RuleStatus>, ConventionsError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare_cached("SELECT normalized_title, status FROM rule_decisions WHERE repo = ?1")
            .map_err(storage)?;
        let rows = stmt.query_map([repo], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(storage)?;
        let mut out = HashMap::new();
        for row in rows {
            let (title, status) = row.map_err(storage)?;
            if let Some(status) = RuleStatus::parse(&status) {
                out.insert(title, status);
            }
        }
        Ok(out)
    }

    fn repos(&self) -> Result<Vec<String>, ConventionsError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare_cached("SELECT repo FROM rulebooks ORDER BY repo").map_err(storage)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(storage)?;
        rows.map(|r| r.map_err(storage)).collect()
    }

    fn global_rules(&self) -> Result<GlobalRules, ConventionsError> {
        read_global_rules(&*self.lock()?)
    }

    fn save_global_rules(&self, rules: &GlobalRules) -> Result<(), ConventionsError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(storage)?;
        write_global_rules(&tx, rules)?;
        tx.commit().map_err(storage)
    }

    fn turned_off(&self, repo: &str) -> Result<HashSet<String>, ConventionsError> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare_cached("SELECT rule_id FROM global_rules_turned_off WHERE repo = ?1").map_err(storage)?;
        let rows = stmt.query_map([repo], |r| r.get::<_, String>(0)).map_err(storage)?;
        rows.map(|r| r.map_err(storage)).collect()
    }

    fn set_turned_off(&self, repo: &str, rule_id: &str, off: bool) -> Result<(), ConventionsError> {
        write_turned_off(&*self.lock()?, repo, rule_id, off)
    }

    fn save_shared_rule(&self, change: SharedRule<'_>) -> Result<(), ConventionsError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(storage)?;
        write_global_rules(&tx, change.global)?;
        if let Some(rule_id) = change.shared_id {
            write_turned_off(&tx, &change.remaining.repo, rule_id, false)?;
        }
        upsert_rulebook(&tx, change.remaining)?;
        upsert_decision(&tx, &change.remaining.repo, change.replaced)?;
        tx.commit().map_err(storage)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::*;
    use crate::domain::rulebook::{FileLine, Rule, RuleKind};

    fn rulebook(repo: &str) -> Rulebook {
        Rulebook {
            repo: repo.into(),
            fingerprint: "fp".into(),
            rules: vec![Rule {
                id: "R1".into(),
                title: "Domain is pure".into(),
                description: "No IO in domain.".into(),
                kind: RuleKind::Explicit,
                status: RuleStatus::Approved,
                scope_globs: vec!["src/**".into()],
                examples: vec![FileLine { file: "CLAUDE.md".into(), line: 3, quote: "domain is pure".into() }],
                lint_suggestion: Some("deny imports".into()),
            }],
            created_at: DateTime::parse_from_rfc3339("2026-11-01T10:00:00Z").unwrap().with_timezone(&Utc),
        }
    }

    #[test]
    fn round_trips_rulebooks_and_decisions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data/qgate.db");
        let store = SqliteRulebookStore::open(&path).unwrap();
        assert_eq!(store.load("/repos/a").unwrap(), None);
        store.save(&rulebook("/repos/b")).unwrap();
        store.save(&rulebook("/repos/a")).unwrap();
        let mut updated = rulebook("/repos/a");
        updated.fingerprint = "fp2".into();
        let decision = RuleDecision {
            normalized_title: "domain is pure".into(),
            status: RuleStatus::Rejected,
            decided_at: Utc::now(),
        };
        store.save_with_decision(&updated, &decision).unwrap();
        store.save_with_decision(&updated, &RuleDecision { status: RuleStatus::Approved, ..decision }).unwrap();
        drop(store);

        let reopened = SqliteRulebookStore::open(&path).unwrap();
        assert_eq!(reopened.load("/repos/a").unwrap(), Some(updated));
        assert_eq!(reopened.repos().unwrap(), ["/repos/a", "/repos/b"]);
        assert_eq!(
            reopened.decisions("/repos/a").unwrap(),
            HashMap::from([("domain is pure".into(), RuleStatus::Approved)])
        );
        assert!(reopened.decisions("/repos/b").unwrap().is_empty());
        assert_eq!(current_version(&reopened.lock().unwrap()).unwrap(), MIGRATIONS.len());
    }

    fn shared_rule_change(store: &SqliteRulebookStore) -> Result<(), ConventionsError> {
        let mut remaining = rulebook("/repos/a");
        let rule = remaining.rules.remove(0);
        let global = GlobalRules { rules: vec![Rule { id: "G1".into(), ..rule }], ..GlobalRules::default() };
        let replaced = RuleDecision {
            normalized_title: "domain is pure".into(),
            status: RuleStatus::Rejected,
            decided_at: Utc::now(),
        };
        store.save_shared_rule(SharedRule {
            global: &global,
            shared_id: Some("G1"),
            remaining: &remaining,
            replaced: &replaced,
        })
    }

    #[test]
    fn a_shared_rule_is_saved_with_its_rulebook_and_decision() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteRulebookStore::open(&dir.path().join("qgate.db")).unwrap();
        store.save(&rulebook("/repos/a")).unwrap();
        store.set_turned_off("/repos/a", "G1", true).unwrap();

        shared_rule_change(&store).unwrap();

        assert_eq!(store.global_rules().unwrap().rules.len(), 1);
        assert!(store.load("/repos/a").unwrap().unwrap().rules.is_empty());
        assert_eq!(store.decisions("/repos/a").unwrap()["domain is pure"], RuleStatus::Rejected);
        assert!(store.turned_off("/repos/a").unwrap().is_empty());
    }

    #[test]
    fn a_shared_rule_that_cannot_be_saved_completely_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteRulebookStore::open(&dir.path().join("qgate.db")).unwrap();
        let before = rulebook("/repos/a");
        store.save(&before).unwrap();
        store.set_turned_off("/repos/a", "G1", true).unwrap();
        store
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON rule_decisions BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )
            .unwrap();

        assert!(shared_rule_change(&store).is_err());

        assert_eq!(store.global_rules().unwrap(), GlobalRules::default());
        assert_eq!(store.load("/repos/a").unwrap().unwrap(), before);
        assert_eq!(store.turned_off("/repos/a").unwrap().len(), 1);
    }

    #[test]
    fn round_trips_global_rules_and_forgets_exceptions_of_removed_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qgate.db");
        let store = SqliteRulebookStore::open(&path).unwrap();
        assert_eq!(store.global_rules().unwrap(), GlobalRules::default());

        let global = |ids: &[&str]| GlobalRules {
            rules: ids.iter().map(|id| Rule { id: id.to_string(), ..rulebook("/r").rules.remove(0) }).collect(),
        };
        store.save_global_rules(&global(&["G1", "G2"])).unwrap();
        store.set_turned_off("/repos/a", "G1", true).unwrap();
        store.set_turned_off("/repos/a", "G1", true).unwrap();
        store.set_turned_off("/repos/a", "G2", true).unwrap();
        store.set_turned_off("/repos/b", "G1", true).unwrap();
        store.set_turned_off("/repos/b", "G1", false).unwrap();
        drop(store);

        let reopened = SqliteRulebookStore::open(&path).unwrap();
        assert_eq!(reopened.global_rules().unwrap(), global(&["G1", "G2"]));
        assert_eq!(reopened.turned_off("/repos/a").unwrap(), HashSet::from(["G1".to_string(), "G2".to_string()]));
        assert!(reopened.turned_off("/repos/b").unwrap().is_empty());
        assert!(reopened.repos().unwrap().is_empty());

        reopened.save_global_rules(&global(&["G1"])).unwrap();
        assert_eq!(reopened.turned_off("/repos/a").unwrap(), HashSet::from(["G1".to_string()]));
    }

    #[test]
    fn upgrades_the_first_schema_without_touching_rulebooks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qgate.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE conventions_schema_version (version INTEGER NOT NULL PRIMARY KEY)")
                .unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.execute("INSERT INTO conventions_schema_version VALUES (1)", []).unwrap();
            upsert_rulebook(&conn, &rulebook("/repos/a")).unwrap();
        }
        let store = SqliteRulebookStore::open(&path).unwrap();
        assert_eq!(store.load("/repos/a").unwrap(), Some(rulebook("/repos/a")));
        assert_eq!(store.global_rules().unwrap(), GlobalRules::default());
    }

    #[test]
    fn rejects_newer_schema_and_unreadable_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qgate.db");
        let store = SqliteRulebookStore::open(&path).unwrap();
        {
            let conn = store.lock().unwrap();
            conn.execute("INSERT INTO rulebooks VALUES ('r', 'f', 'now', 'not json')", []).unwrap();
            conn.execute("INSERT INTO rule_decisions VALUES ('r', 't', 'weird', 'now')", []).unwrap();
            conn.execute("INSERT INTO conventions_schema_version VALUES (99)", []).unwrap();
        }
        assert!(matches!(store.load("r"), Err(ConventionsError::Storage(_))));
        assert!(store.decisions("r").unwrap().is_empty());
        drop(store);
        assert!(SqliteRulebookStore::open(&path).is_err());
    }
}
