use std::sync::Arc;

use super::ports::{Clock, EvalError, Insertion, LocalCaseFilter, LocalCaseStore};
use crate::domain::local_case::{LocalCase, LocalCaseInput, LocalCaseStatus, cases_to_archive};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddOutcome {
    Added { id: String, archived: Vec<String> },
    Duplicate { existing_id: String },
}

pub struct AddLocalCase {
    store: Arc<dyn LocalCaseStore>,
    clock: Clock,
}

impl AddLocalCase {
    pub fn new(store: Arc<dyn LocalCaseStore>, clock: Clock) -> Self {
        Self { store, clock }
    }

    pub fn execute(&self, input: LocalCaseInput, retention_cap: usize) -> Result<AddOutcome, EvalError> {
        let case = LocalCase::new(input, (self.clock)())?;
        match self.store.insert_if_new(&case)? {
            Insertion::Duplicate { existing_id } => Ok(AddOutcome::Duplicate { existing_id }),
            Insertion::Inserted => {
                let archived = self.apply_retention(&case.repo_name, retention_cap, &case.id)?;
                Ok(AddOutcome::Added { id: case.id, archived })
            }
        }
    }

    fn apply_retention(&self, repo_name: &str, cap: usize, keep: &str) -> Result<Vec<String>, EvalError> {
        let active = self
            .store
            .list(&LocalCaseFilter { repo_name: Some(repo_name.to_string()), status: Some(LocalCaseStatus::Active) })?;
        let overflow = cases_to_archive(&active, cap, keep);
        for id in &overflow {
            self.store.set_status(id, LocalCaseStatus::Archived)?;
        }
        Ok(overflow)
    }
}

pub struct ManageLocalCases {
    store: Arc<dyn LocalCaseStore>,
}

impl ManageLocalCases {
    pub fn new(store: Arc<dyn LocalCaseStore>) -> Self {
        Self { store }
    }

    pub fn list(&self, filter: &LocalCaseFilter) -> Result<Vec<LocalCase>, EvalError> {
        self.store.list(filter)
    }

    pub fn activate(&self, id: &str) -> Result<(), EvalError> {
        self.set_status(id, LocalCaseStatus::Active)
    }

    pub fn archive(&self, id: &str) -> Result<(), EvalError> {
        self.set_status(id, LocalCaseStatus::Archived)
    }

    pub fn delete(&self, id: &str) -> Result<(), EvalError> {
        if self.store.delete(id)? { Ok(()) } else { Err(not_found(id)) }
    }

    fn set_status(&self, id: &str, status: LocalCaseStatus) -> Result<(), EvalError> {
        if self.store.set_status(id, status)? { Ok(()) } else { Err(not_found(id)) }
    }
}

fn not_found(id: &str) -> EvalError {
    EvalError::NotFound(format!("no local case '{id}'"))
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;
    use crate::application::test_support::MemoryLocalCases;
    use crate::domain::case::{ExpectedFinding, GoldenCase};
    use crate::domain::local_case::LocalCaseOrigin;
    use qgate_review::application::Category;

    const BASE: &str = "1111111111111111111111111111111111111111";

    fn input(id: &str, head: &str, origin: LocalCaseOrigin) -> LocalCaseInput {
        LocalCaseInput {
            repo_name: "shop".into(),
            repo_path: "/repos/shop".into(),
            base_commit: BASE.into(),
            head_commit: head.into(),
            origin,
            case: GoldenCase {
                id: id.into(),
                description: String::new(),
                language: "go".into(),
                ticket: None,
                rule: None,
                criteria: Vec::new(),
                expected: vec![ExpectedFinding {
                    file: "a.go".into(),
                    line: 1,
                    line_tolerance: 3,
                    category: Category::Security,
                    min_severity: None,
                }],
                forbidden: Vec::new(),
            },
        }
    }

    fn head(n: u8) -> String {
        format!("{:040x}", n as u128 + 0x2000)
    }

    fn clock_on(day: u32) -> Clock {
        Arc::new(move || Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0).unwrap())
    }

    fn use_case(store: Arc<MemoryLocalCases>) -> AddLocalCase {
        AddLocalCase::new(store, clock_on(1))
    }

    #[test]
    fn a_new_case_is_stored_as_active() {
        let store = Arc::new(MemoryLocalCases::default());

        let outcome =
            use_case(store.clone()).execute(input("run-1", &head(1), LocalCaseOrigin::Generated), 20).unwrap();

        assert_eq!(outcome, AddOutcome::Added { id: "run-1".into(), archived: vec![] });
        assert_eq!(store.get("run-1").unwrap().unwrap().status, LocalCaseStatus::Active);
    }

    #[test]
    fn the_same_commit_pair_is_reported_as_a_duplicate_and_not_stored_twice() {
        let store = Arc::new(MemoryLocalCases::default());
        let add = use_case(store.clone());
        add.execute(input("first", &head(1), LocalCaseOrigin::Generated), 20).unwrap();

        let outcome = add.execute(input("second", &head(1), LocalCaseOrigin::Generated), 20).unwrap();

        assert_eq!(outcome, AddOutcome::Duplicate { existing_id: "first".into() });
        assert_eq!(store.list(&LocalCaseFilter::default()).unwrap().len(), 1);
    }

    #[test]
    fn an_invalid_case_is_refused_before_it_reaches_the_store() {
        let store = Arc::new(MemoryLocalCases::default());
        let mut bad = input("ok", &head(1), LocalCaseOrigin::Generated);
        bad.case.id = "Bad_ID".into();

        let result = use_case(store.clone()).execute(bad, 20);

        assert!(matches!(result, Err(EvalError::Case(_))));
        assert!(store.list(&LocalCaseFilter::default()).unwrap().is_empty());
    }

    #[test]
    fn retention_archives_the_oldest_cases_of_the_same_repo_beyond_the_cap() {
        let store = Arc::new(MemoryLocalCases::default());
        let added_on = |day: u32| AddLocalCase::new(store.clone(), clock_on(day));
        added_on(1).execute(input("old", &head(1), LocalCaseOrigin::Imported { run_id: 1 }), 2).unwrap();
        added_on(2).execute(input("mid", &head(2), LocalCaseOrigin::Imported { run_id: 2 }), 2).unwrap();

        let outcome = added_on(3).execute(input("new", &head(3), LocalCaseOrigin::Imported { run_id: 3 }), 2).unwrap();

        assert_eq!(outcome, AddOutcome::Added { id: "new".into(), archived: vec!["old".into()] });
        assert_eq!(store.get("old").unwrap().unwrap().status, LocalCaseStatus::Archived);
        assert_eq!(store.get("mid").unwrap().unwrap().status, LocalCaseStatus::Active);
    }

    #[test]
    fn retention_is_per_repo() {
        let store = Arc::new(MemoryLocalCases::default());
        let added_on = |day: u32| AddLocalCase::new(store.clone(), clock_on(day));
        let mut other = input("other", &head(9), LocalCaseOrigin::Imported { run_id: 9 });
        other.repo_name = "other".into();
        added_on(1).execute(other, 1).unwrap();
        added_on(2).execute(input("first", &head(1), LocalCaseOrigin::Imported { run_id: 1 }), 1).unwrap();

        let outcome =
            added_on(3).execute(input("second", &head(2), LocalCaseOrigin::Imported { run_id: 2 }), 1).unwrap();

        assert_eq!(outcome, AddOutcome::Added { id: "second".into(), archived: vec!["first".into()] });
        assert_eq!(store.get("other").unwrap().unwrap().status, LocalCaseStatus::Active);
        assert_eq!(store.get("second").unwrap().unwrap().status, LocalCaseStatus::Active);
        assert_eq!(store.get("first").unwrap().unwrap().status, LocalCaseStatus::Archived);
    }

    #[test]
    fn manage_changes_status_and_reports_unknown_ids() {
        let store = Arc::new(MemoryLocalCases::default());
        use_case(store.clone()).execute(input("a", &head(1), LocalCaseOrigin::Generated), 20).unwrap();
        let manage = ManageLocalCases::new(store.clone());

        manage.archive("a").unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().status, LocalCaseStatus::Archived);
        manage.activate("a").unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().status, LocalCaseStatus::Active);
        manage.delete("a").unwrap();
        assert!(store.get("a").unwrap().is_none());

        assert!(matches!(manage.archive("a"), Err(EvalError::NotFound(m)) if m.contains("'a'")));
        assert!(matches!(manage.delete("a"), Err(EvalError::NotFound(_))));
    }

    #[test]
    fn manage_lists_through_the_filter() {
        let store = Arc::new(MemoryLocalCases::default());
        use_case(store.clone()).execute(input("a", &head(1), LocalCaseOrigin::Generated), 20).unwrap();
        ManageLocalCases::new(store.clone()).archive("a").unwrap();

        let active = ManageLocalCases::new(store.clone())
            .list(&LocalCaseFilter { repo_name: None, status: Some(LocalCaseStatus::Active) })
            .unwrap();

        assert!(active.is_empty());
    }
}
