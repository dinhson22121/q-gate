use std::sync::Arc;

use super::error::EvidenceError;
use super::ports::{EnvironmentAuthStore, EnvironmentStore};
use crate::domain::environment::{Environment, EnvironmentDraft, UNSAVED_ID};

pub struct ManageEnvironments {
    store: Arc<dyn EnvironmentStore>,
    logins: Option<Arc<dyn EnvironmentAuthStore>>,
}

impl ManageEnvironments {
    pub fn new(store: Arc<dyn EnvironmentStore>) -> Self {
        Self { store, logins: None }
    }

    pub fn with_logins(self, logins: Arc<dyn EnvironmentAuthStore>) -> Self {
        Self { logins: Some(logins), ..self }
    }

    pub fn list(&self) -> Result<Vec<Environment>, EvidenceError> {
        self.store.list()
    }

    pub fn get(&self, id: i64) -> Result<Environment, EvidenceError> {
        self.store.get(id)?.ok_or(EvidenceError::NotFound)
    }

    pub fn create(&self, draft: EnvironmentDraft) -> Result<Environment, EvidenceError> {
        let candidate = Environment::new(UNSAVED_ID, draft)?;
        self.ensure_name_free(candidate.name(), None)?;
        let id = self.store.insert(&candidate)?;
        Ok(candidate.with_id(id))
    }

    pub fn update(&self, id: i64, draft: EnvironmentDraft) -> Result<Environment, EvidenceError> {
        self.ensure_exists(id)?;
        let candidate = Environment::new(id, draft)?;
        self.ensure_name_free(candidate.name(), Some(id))?;
        self.store.update(&candidate)?;
        Ok(candidate)
    }

    pub fn delete(&self, id: i64) -> Result<(), EvidenceError> {
        self.ensure_exists(id)?;
        if let Some(logins) = &self.logins {
            logins.delete(id)?;
        }
        self.store.delete(id)
    }

    fn ensure_exists(&self, id: i64) -> Result<(), EvidenceError> {
        match self.store.get(id)? {
            Some(_) => Ok(()),
            None => Err(EvidenceError::NotFound),
        }
    }

    fn ensure_name_free(&self, name: &str, except: Option<i64>) -> Result<(), EvidenceError> {
        let taken = self
            .store
            .list()?
            .iter()
            .any(|environment| Some(environment.id()) != except && environment.name().eq_ignore_ascii_case(name));
        if taken { Err(EvidenceError::NameTaken) } else { Ok(()) }
    }
}

#[cfg(test)]
#[path = "environments_tests.rs"]
mod tests;
