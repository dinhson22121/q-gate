use super::error::EvidenceError;
use crate::domain::environment::Environment;

pub trait EnvironmentStore: Send + Sync {
    fn list(&self) -> Result<Vec<Environment>, EvidenceError>;
    fn get(&self, id: i64) -> Result<Option<Environment>, EvidenceError>;
    fn insert(&self, environment: &Environment) -> Result<i64, EvidenceError>;
    fn update(&self, environment: &Environment) -> Result<(), EvidenceError>;
    fn delete(&self, id: i64) -> Result<(), EvidenceError>;
}
