use std::sync::Mutex;

use super::*;
use crate::domain::environment::{EnvironmentError, EnvironmentKind};

#[derive(Default)]
struct MemoryStore {
    rows: Mutex<Vec<Environment>>,
}

impl EnvironmentStore for MemoryStore {
    fn list(&self) -> Result<Vec<Environment>, EvidenceError> {
        Ok(self.rows.lock().unwrap().clone())
    }

    fn get(&self, id: i64) -> Result<Option<Environment>, EvidenceError> {
        Ok(self.rows.lock().unwrap().iter().find(|environment| environment.id() == id).cloned())
    }

    fn insert(&self, environment: &Environment) -> Result<i64, EvidenceError> {
        let mut rows = self.rows.lock().unwrap();
        let id = i64::try_from(rows.len()).unwrap() + 1;
        rows.push(environment.clone().with_id(id));
        Ok(id)
    }

    fn update(&self, environment: &Environment) -> Result<(), EvidenceError> {
        let mut rows = self.rows.lock().unwrap();
        let row = rows.iter_mut().find(|row| row.id() == environment.id()).ok_or(EvidenceError::NotFound)?;
        *row = environment.clone();
        Ok(())
    }

    fn delete(&self, id: i64) -> Result<(), EvidenceError> {
        let mut rows = self.rows.lock().unwrap();
        let before = rows.len();
        rows.retain(|environment| environment.id() != id);
        if rows.len() == before { Err(EvidenceError::NotFound) } else { Ok(()) }
    }
}

fn service() -> ManageEnvironments {
    ManageEnvironments::new(Arc::new(MemoryStore::default()))
}

fn draft(name: &str) -> EnvironmentDraft {
    EnvironmentDraft {
        name: name.into(),
        kind: EnvironmentKind::Dev,
        ui_url: None,
        api_url: Some("https://api.example.com".into()),
        extra_hosts: Vec::new(),
        production_enabled: false,
    }
}

#[test]
fn creates_and_lists_environments_with_store_assigned_ids() {
    let service = service();
    let created = service.create(draft("Dev")).unwrap();
    assert_eq!(created.id(), 1);
    assert_eq!(created.name(), "Dev");
    assert_eq!(service.list().unwrap(), vec![created]);
}

#[test]
fn name_clashes_are_refused_case_insensitively_except_for_the_row_itself() {
    let service = service();
    service.create(draft("Dev")).unwrap();
    let staging = service.create(draft("Staging")).unwrap();

    assert_eq!(service.create(draft("DEV")).unwrap_err(), EvidenceError::NameTaken);
    assert_eq!(service.update(staging.id(), draft("dev")).unwrap_err(), EvidenceError::NameTaken);
    assert_eq!(service.update(staging.id(), draft("staging")).unwrap().name(), "staging");
}

#[test]
fn updates_and_deletes_existing_environments() {
    let service = service();
    let created = service.create(draft("Dev")).unwrap();
    let updated = service.update(created.id(), draft("Qa")).unwrap();
    assert_eq!(service.list().unwrap(), vec![updated]);
    service.delete(created.id()).unwrap();
    assert!(service.list().unwrap().is_empty());
}

#[test]
fn missing_environments_are_not_found() {
    let service = service();
    assert_eq!(service.update(9, draft("Dev")).unwrap_err(), EvidenceError::NotFound);
    assert_eq!(service.delete(9).unwrap_err(), EvidenceError::NotFound);
}

#[test]
fn invalid_drafts_name_their_field() {
    let service = service();
    let error = service.create(EnvironmentDraft { name: " ".into(), ..draft("x") }).unwrap_err();
    assert_eq!(
        error,
        EvidenceError::Invalid(EnvironmentError { field: "name", message: "must be 1-60 characters".into() })
    );
}
