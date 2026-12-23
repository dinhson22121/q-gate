use std::sync::Mutex;

use super::*;
use crate::domain::auth::{AccountStatus, FlowSecrets};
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

#[derive(Default)]
struct MemoryLogins {
    ids: Mutex<Vec<i64>>,
    broken: bool,
}

impl EnvironmentAuthStore for MemoryLogins {
    fn get_status(&self, env_id: i64) -> Result<AccountStatus, EvidenceError> {
        Ok(AccountStatus { configured: self.ids.lock().unwrap().contains(&env_id), username: None })
    }

    fn load_secrets(&self, _env_id: i64) -> Result<Option<FlowSecrets>, EvidenceError> {
        Ok(None)
    }

    fn save(&self, env_id: i64, _username: &str, _password: &str) -> Result<AccountStatus, EvidenceError> {
        self.ids.lock().unwrap().push(env_id);
        self.get_status(env_id)
    }

    fn delete(&self, env_id: i64) -> Result<(), EvidenceError> {
        if self.broken {
            return Err(EvidenceError::Storage("credentials are locked".into()));
        }
        self.ids.lock().unwrap().retain(|id| *id != env_id);
        Ok(())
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

#[test]
fn deleting_an_environment_deletes_its_login_only() {
    let logins = Arc::new(MemoryLogins::default());
    let service = service().with_logins(logins.clone());
    let (dev, qa) = (service.create(draft("Dev")).unwrap(), service.create(draft("Qa")).unwrap());
    logins.save(dev.id(), "tester", "secret").unwrap();
    logins.save(qa.id(), "tester", "secret").unwrap();
    service.delete(dev.id()).unwrap();
    assert!(!logins.get_status(dev.id()).unwrap().configured);
    assert!(logins.get_status(qa.id()).unwrap().configured);
}

#[test]
fn an_environment_stays_when_its_login_cannot_be_deleted() {
    let logins = Arc::new(MemoryLogins { broken: true, ..MemoryLogins::default() });
    let service = service().with_logins(logins);
    let dev = service.create(draft("Dev")).unwrap();
    assert!(matches!(service.delete(dev.id()), Err(EvidenceError::Storage(_))));
    assert_eq!(service.list().unwrap(), [dev]);
}
