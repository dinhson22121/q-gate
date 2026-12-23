use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Row, params};

use super::sqlite_store::{SqliteEvalStore, storage};
use crate::application::{EvalError, Insertion, LocalCaseFilter, LocalCaseStore};
use crate::domain::case::GoldenCase;
use crate::domain::local_case::{LocalCase, LocalCaseOrigin, LocalCaseStatus, validate_commit};

const LOCAL_COLUMNS: &str =
    "id, dedupe_key, repo_name, repo_path, base_commit, head_commit, origin, status, labels, created_at";

struct Raw {
    id: String,
    dedupe_key: String,
    repo_name: String,
    repo_path: String,
    base_commit: String,
    head_commit: String,
    origin: String,
    status: String,
    labels: String,
    created_at: String,
}

fn read_raw(row: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: row.get(0)?,
        dedupe_key: row.get(1)?,
        repo_name: row.get(2)?,
        repo_path: row.get(3)?,
        base_commit: row.get(4)?,
        head_commit: row.get(5)?,
        origin: row.get(6)?,
        status: row.get(7)?,
        labels: row.get(8)?,
        created_at: row.get(9)?,
    })
}

fn into_local_case(raw: Raw) -> Result<LocalCase, EvalError> {
    for commit in [&raw.base_commit, &raw.head_commit] {
        validate_commit(commit).map_err(|e| EvalError::Storage(format!("local case '{}' is corrupt: {e}", raw.id)))?;
    }
    let status = LocalCaseStatus::parse(&raw.status)
        .ok_or_else(|| EvalError::Storage(format!("unknown local case status '{}'", raw.status)))?;
    Ok(LocalCase {
        id: raw.id,
        repo_name: raw.repo_name,
        repo_path: raw.repo_path,
        base_commit: raw.base_commit,
        head_commit: raw.head_commit,
        origin: serde_json::from_str::<LocalCaseOrigin>(&raw.origin).map_err(storage)?,
        status,
        case: serde_json::from_str::<GoldenCase>(&raw.labels).map_err(storage)?,
        dedupe_key: raw.dedupe_key,
        created_at: DateTime::parse_from_rfc3339(&raw.created_at).map(|t| t.with_timezone(&Utc)).map_err(storage)?,
    })
}

impl LocalCaseStore for SqliteEvalStore {
    fn insert_if_new(&self, case: &LocalCase) -> Result<Insertion, EvalError> {
        let origin = serde_json::to_string(&case.origin).map_err(storage)?;
        let labels = serde_json::to_string(&case.case).map_err(storage)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(storage)?;
        let existing: Option<String> = tx
            .query_row("SELECT id FROM eval_local_cases WHERE dedupe_key = ?1", [&case.dedupe_key], |row| row.get(0))
            .optional()
            .map_err(storage)?;
        if let Some(existing_id) = existing {
            return Ok(Insertion::Duplicate { existing_id });
        }
        let id_taken: bool = tx
            .query_row("SELECT EXISTS(SELECT 1 FROM eval_local_cases WHERE id = ?1)", [&case.id], |row| row.get(0))
            .map_err(storage)?;
        if id_taken {
            return Err(EvalError::InvalidInput(format!("local case '{}' already exists", case.id)));
        }
        tx.execute(
            "INSERT INTO eval_local_cases
                (id, dedupe_key, repo_name, repo_path, base_commit, head_commit, origin, status, labels, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                case.id,
                case.dedupe_key,
                case.repo_name,
                case.repo_path,
                case.base_commit,
                case.head_commit,
                origin,
                case.status.as_str(),
                labels,
                case.created_at.to_rfc3339()
            ],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(Insertion::Inserted)
    }

    fn list(&self, filter: &LocalCaseFilter) -> Result<Vec<LocalCase>, EvalError> {
        let conn = self.conn();
        let sql = format!(
            "SELECT {LOCAL_COLUMNS} FROM eval_local_cases
             WHERE (?1 IS NULL OR repo_name = ?1) AND (?2 IS NULL OR status = ?2)
             ORDER BY created_at, id"
        );
        let mut statement = conn.prepare(&sql).map_err(storage)?;
        let status = filter.status.map(LocalCaseStatus::as_str);
        let rows = statement
            .query_map(params![filter.repo_name, status], read_raw)
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        rows.into_iter().map(into_local_case).collect()
    }

    fn get(&self, id: &str) -> Result<Option<LocalCase>, EvalError> {
        let conn = self.conn();
        let sql = format!("SELECT {LOCAL_COLUMNS} FROM eval_local_cases WHERE id = ?1");
        let raw = conn.query_row(&sql, [id], read_raw).optional().map_err(storage)?;
        raw.map(into_local_case).transpose()
    }

    fn set_status(&self, id: &str, status: LocalCaseStatus) -> Result<bool, EvalError> {
        let changed = self
            .conn()
            .execute("UPDATE eval_local_cases SET status = ?2 WHERE id = ?1", params![id, status.as_str()])
            .map_err(storage)?;
        Ok(changed > 0)
    }

    fn delete(&self, id: &str) -> Result<bool, EvalError> {
        let removed = self.conn().execute("DELETE FROM eval_local_cases WHERE id = ?1", [id]).map_err(storage)?;
        Ok(removed > 0)
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::domain::case::{ExpectedFinding, GoldenCase};
    use crate::domain::local_case::LocalCaseInput;
    use qgate_review::application::Category;

    const BASE: &str = "1111111111111111111111111111111111111111";

    fn store() -> (tempfile::TempDir, SqliteEvalStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEvalStore::open(dir.path().join("qgate.db")).unwrap();
        (dir, store)
    }

    fn case(id: &str, head: &str, day: u32, origin: LocalCaseOrigin, repo: &str) -> LocalCase {
        LocalCase::new(
            LocalCaseInput {
                repo_name: repo.into(),
                repo_path: format!("/repos/{repo}"),
                base_commit: BASE.into(),
                head_commit: head.into(),
                origin,
                case: GoldenCase {
                    id: id.into(),
                    description: "described".into(),
                    language: "go".into(),
                    ticket: None,
                    rule: None,
                    criteria: Vec::new(),
                    expected: vec![ExpectedFinding {
                        file: "a.go".into(),
                        line: 12,
                        line_tolerance: 3,
                        category: Category::Security,
                        min_severity: None,
                    }],
                    forbidden: Vec::new(),
                },
            },
            Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0).unwrap(),
        )
        .unwrap()
    }

    fn head(n: u8) -> String {
        format!("{:040x}", n as u128 + 0x2000)
    }

    #[test]
    fn a_stored_case_round_trips_with_its_labels_and_origin() {
        let (_dir, store) = store();
        let stored = case("run-7", &head(1), 1, LocalCaseOrigin::Merged { run_id: 7 }, "shop");

        assert_eq!(store.insert_if_new(&stored).unwrap(), Insertion::Inserted);

        assert_eq!(store.get("run-7").unwrap(), Some(stored));
    }

    #[test]
    fn the_same_commit_pair_is_a_duplicate_whatever_its_id() {
        let (_dir, store) = store();
        store.insert_if_new(&case("first", &head(1), 1, LocalCaseOrigin::Generated, "shop")).unwrap();

        let again = store.insert_if_new(&case("second", &head(1), 2, LocalCaseOrigin::Generated, "shop")).unwrap();

        assert_eq!(again, Insertion::Duplicate { existing_id: "first".into() });
        assert_eq!(store.list(&LocalCaseFilter::default()).unwrap().len(), 1);
    }

    #[test]
    fn an_id_already_in_use_is_refused_for_a_different_commit_pair() {
        let (_dir, store) = store();
        store.insert_if_new(&case("taken", &head(1), 1, LocalCaseOrigin::Generated, "shop")).unwrap();

        let result = store.insert_if_new(&case("taken", &head(2), 2, LocalCaseOrigin::Generated, "shop"));

        assert!(matches!(result, Err(EvalError::InvalidInput(m)) if m.contains("taken")));
    }

    #[test]
    fn list_filters_by_repo_and_status_in_creation_order() {
        let (_dir, store) = store();
        store.insert_if_new(&case("late", &head(1), 3, LocalCaseOrigin::Generated, "shop")).unwrap();
        store.insert_if_new(&case("early", &head(2), 1, LocalCaseOrigin::Generated, "shop")).unwrap();
        store.insert_if_new(&case("other", &head(3), 2, LocalCaseOrigin::Generated, "api")).unwrap();
        store.set_status("late", LocalCaseStatus::Archived).unwrap();

        let shop = store.list(&LocalCaseFilter { repo_name: Some("shop".into()), status: None }).unwrap();
        let active = store.list(&LocalCaseFilter { repo_name: None, status: Some(LocalCaseStatus::Active) }).unwrap();

        assert_eq!(shop.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["early", "late"]);
        assert_eq!(active.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["early", "other"]);
    }

    #[test]
    fn status_changes_and_deletes_report_whether_a_case_existed() {
        let (_dir, store) = store();
        store.insert_if_new(&case("a", &head(1), 1, LocalCaseOrigin::Generated, "shop")).unwrap();

        assert!(store.set_status("a", LocalCaseStatus::Draft).unwrap());
        assert_eq!(store.get("a").unwrap().unwrap().status, LocalCaseStatus::Draft);
        assert!(!store.set_status("missing", LocalCaseStatus::Active).unwrap());
        assert!(store.delete("a").unwrap());
        assert!(!store.delete("a").unwrap());
        assert!(store.get("a").unwrap().is_none());
    }

    #[test]
    fn a_row_with_a_corrupt_commit_is_a_storage_error_not_a_case() {
        let (_dir, store) = store();
        let good = case("broken", &head(1), 1, LocalCaseOrigin::Generated, "shop");
        let labels = serde_json::to_string(&good.case).unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO eval_local_cases
                    (id, dedupe_key, repo_name, repo_path, base_commit, head_commit, origin, status, labels, created_at)
                 VALUES ('broken', 'key', 'shop', '/repos/shop', 'not-a-commit', ?1, '{\"kind\":\"generated\"}', 'active', ?2, ?3)",
                params![head(1), labels, good.created_at.to_rfc3339()],
            )
            .unwrap();

        assert!(
            matches!(store.get("broken"), Err(EvalError::Storage(m)) if m.contains("broken") && m.contains("corrupt"))
        );
        assert!(store.list(&LocalCaseFilter::default()).is_err());
    }

    #[test]
    fn saved_runs_keep_their_skipped_cases() {
        let (_dir, store) = store();
        let run =
            crate::application::test_support::sample_run(&[true]).with_skipped(vec![crate::domain::run::SkippedCase {
                case_id: "gone".into(),
                reason: "commit is gone".into(),
            }]);

        let id = crate::application::EvalStore::save(&store, &run).unwrap();

        let loaded = crate::application::EvalStore::get(&store, id).unwrap().unwrap();
        assert_eq!(loaded.skipped, run.skipped);
    }
}
