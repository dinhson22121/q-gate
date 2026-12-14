use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};

use super::sqlite_store::{SqliteEvalStore, storage};
use crate::application::{EvalError, UnfinishedRuns};
use crate::domain::scoring::CaseScore;
use crate::domain::unfinished::{RunSetup, UnfinishedRun};

fn encode(setup: &RunSetup) -> Result<String, EvalError> {
    serde_json::to_string(setup).map_err(storage)
}

impl UnfinishedRuns for SqliteEvalStore {
    fn begin(&self, setup: &RunSetup, at: DateTime<Utc>) -> Result<i64, EvalError> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO eval_unfinished_runs (setup, started_at) VALUES (?1, ?2)",
            params![encode(setup)?, at.to_rfc3339()],
        )
        .map_err(storage)?;
        Ok(conn.last_insert_rowid())
    }

    fn record(&self, id: i64, result: &CaseScore) -> Result<(), EvalError> {
        let json = serde_json::to_string(result).map_err(storage)?;
        self.conn()
            .execute(
                "INSERT OR REPLACE INTO eval_unfinished_results (run_id, case_id, repetition, result)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, result.case_id, result.repetition, json],
            )
            .map_err(storage)?;
        Ok(())
    }

    fn find_unfinished(&self, setup: &RunSetup) -> Result<Option<UnfinishedRun>, EvalError> {
        let conn = self.conn();
        let id = conn
            .query_row(
                "SELECT id FROM eval_unfinished_runs r
                 WHERE setup = ?1 AND EXISTS (SELECT 1 FROM eval_unfinished_results WHERE run_id = r.id)
                 ORDER BY id DESC LIMIT 1",
                [encode(setup)?],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(storage)?;
        let Some(id) = id else { return Ok(None) };
        let mut statement = conn
            .prepare("SELECT result FROM eval_unfinished_results WHERE run_id = ?1 ORDER BY rowid")
            .map_err(storage)?;
        let results = statement
            .query_map([id], |row| row.get::<_, String>(0))
            .map_err(storage)?
            .map(|row| serde_json::from_str::<CaseScore>(&row.map_err(storage)?).map_err(storage))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(UnfinishedRun { id, results }))
    }

    fn finish(&self, id: i64, setup: &RunSetup) -> Result<(), EvalError> {
        self.conn()
            .execute("DELETE FROM eval_unfinished_runs WHERE setup = ?1 AND id <= ?2", params![encode(setup)?, id])
            .map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::EvalStore;
    use crate::application::test_support::setup;
    use crate::domain::fixtures::score;

    fn store() -> (tempfile::TempDir, SqliteEvalStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEvalStore::open(dir.path().join("qgate.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn recorded_results_survive_reopening_and_stay_out_of_the_finished_runs() {
        let (dir, store) = store();
        let id = store.begin(&setup(), Utc::now()).unwrap();
        store.record(id, &score("a", 0, &[true], 0)).unwrap();
        store.record(id, &score("a", 0, &[false], 0)).unwrap();
        store.record(id, &score("b", 0, &[true], 0)).unwrap();
        drop(store);

        let reopened = SqliteEvalStore::open(dir.path().join("qgate.db")).unwrap();
        let found = reopened.find_unfinished(&setup()).unwrap().unwrap();

        assert_eq!(found.id, id);
        let caught: Vec<(&str, bool)> =
            found.results.iter().map(|r| (r.case_id.as_str(), r.expected[0].caught)).collect();
        assert_eq!(caught, [("a", false), ("b", true)], "a repeated case replaces its older result");
        assert!(reopened.list(10).unwrap().is_empty());
    }

    #[test]
    fn only_a_run_with_results_and_the_same_setup_is_found() {
        let (_dir, store) = store();
        let id = store.begin(&setup(), Utc::now()).unwrap();
        assert!(store.find_unfinished(&setup()).unwrap().is_none());
        store.record(id, &score("a", 0, &[true], 0)).unwrap();
        store.begin(&setup(), Utc::now()).unwrap();

        let other = RunSetup { settings_hash: "other".into(), ..setup() };

        assert_eq!(store.find_unfinished(&setup()).unwrap().unwrap().id, id);
        assert!(store.find_unfinished(&other).unwrap().is_none());
    }

    #[test]
    fn finishing_removes_the_run_and_older_ones_with_the_same_setup() {
        let (_dir, store) = store();
        let other = RunSetup { with_tests: true, ..setup() };
        let mut last = 0;
        for setup in [&setup(), &other, &setup()] {
            last = store.begin(setup, Utc::now()).unwrap();
            store.record(last, &score("a", 0, &[true], 0)).unwrap();
        }

        store.finish(last, &setup()).unwrap();

        assert!(store.find_unfinished(&setup()).unwrap().is_none());
        assert!(store.find_unfinished(&other).unwrap().is_some());
    }
}
