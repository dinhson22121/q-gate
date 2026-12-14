use serde::{Deserialize, Serialize};

use super::scoring::CaseScore;
use qgate_history::application::RunProvenance;

/// Everything that must be equal before results of a stopped run may be reused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSetup {
    pub provenance: RunProvenance,
    pub settings_hash: String,
    pub runs_per_case: u32,
    pub with_tests: bool,
    pub custom_cases: bool,
    pub only: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnfinishedRun {
    pub id: i64,
    pub results: Vec<CaseScore>,
}

impl UnfinishedRun {
    pub fn finished(&self, case_id: &str, content_hash: &str, repetition: u32) -> Option<&CaseScore> {
        self.results
            .iter()
            .find(|r| r.case_id == case_id && r.repetition == repetition && r.content_hash == content_hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::fixtures::score;

    #[test]
    fn a_result_is_reused_only_for_the_same_case_content_and_repetition() {
        let run = UnfinishedRun { id: 1, results: vec![score("a", 0, &[true], 0)] };

        assert!(run.finished("a", "hash-a", 0).is_some());
        assert!(run.finished("a", "hash-a", 1).is_none());
        assert!(run.finished("a", "edited", 0).is_none());
        assert!(run.finished("b", "hash-a", 0).is_none());
    }
}
