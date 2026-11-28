use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::TimeZone;
use futures::future::BoxFuture;

use super::ports::{
    CaseRepository, CaseWorkspace, Clock, CommitWorkspace, EvalError, EvalStore, Insertion, LoadedCase,
    LocalCaseFilter, LocalCaseStore, MaterializedRepo, NewCase, ReviewJob, ReviewRunner,
};
use crate::eval::domain::case::parse_case;
use crate::eval::domain::fixtures::score;
use crate::eval::domain::local_case::{LocalCase, LocalCaseStatus};
use crate::eval::domain::run::EvalRun;
use crate::history::application::RunProvenance;
use crate::review::application::{
    Category, CriterionAssessment, CriterionStatus, Requirements, RequirementsReport, ReviewReport, Severity,
};

pub fn provenance() -> RunProvenance {
    RunProvenance { model: "m".into(), claude_cli_version: "1.0".into(), prompt_hash: "h".repeat(64) }
}

pub fn fixed_clock() -> Clock {
    Arc::new(|| chrono::Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap())
}

pub fn sample_run(caught: &[bool]) -> EvalRun {
    EvalRun::new(fixed_clock()(), provenance(), 1, false, vec![score("a", 0, caught, 0)])
}

pub fn report_with(
    findings: &[(&str, u32, Category, Severity)],
    statuses: &[(&str, CriterionStatus)],
    cost: f64,
) -> ReviewReport {
    use crate::review::domain::finding::fixtures::finding;
    let findings = findings
        .iter()
        .map(|(file, line, category, severity)| {
            let mut f = finding(file, *line, *severity, "evidence");
            f.category = *category;
            f
        })
        .collect();
    let requirements = (!statuses.is_empty()).then(|| RequirementsReport {
        requirements: Requirements { key: "KAN-1".into(), title: String::new(), url: None, criteria: Vec::new() },
        assessments: statuses
            .iter()
            .map(|(id, status)| CriterionAssessment {
                criterion_id: (*id).into(),
                status: *status,
                explanation: String::new(),
                evidence: Vec::new(),
                reason: None,
                retried: false,
                human: None,
            })
            .collect(),
    });
    ReviewReport { findings, requirements, estimated_cost_usd: Some(cost), ..ReviewReport::default() }
}

pub struct FakeCases {
    cases: BTreeMap<String, String>,
    pub written: Mutex<Vec<NewCase>>,
}

impl FakeCases {
    pub fn new(cases: &[(&str, &str)]) -> Self {
        Self {
            cases: cases.iter().map(|(id, toml)| (id.to_string(), toml.to_string())).collect(),
            written: Mutex::default(),
        }
    }
}

impl CaseRepository for FakeCases {
    fn ids(&self) -> Result<Vec<String>, EvalError> {
        Ok(self.cases.keys().cloned().collect())
    }

    fn load(&self, id: &str) -> Result<LoadedCase, EvalError> {
        let text = self.cases.get(id).ok_or_else(|| EvalError::NotFound(id.into()))?;
        Ok(LoadedCase {
            case: parse_case(text)?,
            base_dir: PathBuf::from("/base"),
            patch: String::new(),
            content_hash: format!("hash-of-{id}"),
        })
    }

    fn write(&self, case: &NewCase) -> Result<(), EvalError> {
        if self.cases.contains_key(&case.case.id) {
            return Err(EvalError::InvalidInput(format!("case '{}' already exists", case.case.id)));
        }
        self.written.lock().unwrap().push(case.clone());
        Ok(())
    }
}

#[derive(Default)]
pub struct FakeWorkspace {
    count: Mutex<usize>,
}

impl FakeWorkspace {
    pub fn materialized(&self) -> usize {
        *self.count.lock().unwrap()
    }
}

impl CaseWorkspace for FakeWorkspace {
    fn materialize<'a>(&'a self, _case: &'a LoadedCase) -> BoxFuture<'a, Result<MaterializedRepo, EvalError>> {
        *self.count.lock().unwrap() += 1;
        Box::pin(async {
            Ok(MaterializedRepo {
                root: PathBuf::from("/repo"),
                base: "base-sha".into(),
                head: "head-sha".into(),
                lease: Box::new(()),
            })
        })
    }
}

pub struct ScriptedRunner {
    replies: Mutex<std::collections::VecDeque<Result<ReviewReport, EvalError>>>,
    jobs: Mutex<Vec<ReviewJob>>,
}

impl ScriptedRunner {
    pub fn new(replies: Vec<Result<ReviewReport, EvalError>>) -> Self {
        Self { replies: Mutex::new(replies.into()), jobs: Mutex::default() }
    }

    pub fn jobs(&self) -> Vec<ReviewJob> {
        self.jobs.lock().unwrap().clone()
    }
}

impl ReviewRunner for ScriptedRunner {
    fn run<'a>(&'a self, job: &'a ReviewJob) -> BoxFuture<'a, Result<ReviewReport, EvalError>> {
        self.jobs.lock().unwrap().push(job.clone());
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| Ok(ReviewReport::default()));
        Box::pin(async move { reply })
    }
}

#[derive(Default)]
pub struct MemoryStore {
    runs: Mutex<Vec<EvalRun>>,
}

impl EvalStore for MemoryStore {
    fn save(&self, run: &EvalRun) -> Result<i64, EvalError> {
        let mut runs = self.runs.lock().unwrap();
        let id = runs.len() as i64 + 1;
        runs.push(EvalRun { id, ..run.clone() });
        Ok(id)
    }

    fn get(&self, id: i64) -> Result<Option<EvalRun>, EvalError> {
        Ok(self.runs.lock().unwrap().iter().find(|r| r.id == id).cloned())
    }

    fn latest(&self) -> Result<Option<EvalRun>, EvalError> {
        Ok(self.runs.lock().unwrap().last().cloned())
    }

    fn latest_for(&self, provenance: &RunProvenance) -> Result<Option<EvalRun>, EvalError> {
        Ok(self.runs.lock().unwrap().iter().rev().find(|r| &r.provenance == provenance).cloned())
    }

    fn latest_full(&self) -> Result<Option<EvalRun>, EvalError> {
        Ok(self.runs.lock().unwrap().iter().rev().find(|r| !r.partial).cloned())
    }

    fn previous_full_to(&self, id: i64) -> Result<Option<EvalRun>, EvalError> {
        Ok(self.runs.lock().unwrap().iter().rev().find(|r| r.id < id && !r.partial).cloned())
    }

    fn list(&self, limit: u32) -> Result<Vec<EvalRun>, EvalError> {
        Ok(self.runs.lock().unwrap().iter().rev().take(limit as usize).cloned().collect())
    }
}

#[derive(Default)]
pub struct MemoryLocalCases {
    cases: Mutex<Vec<LocalCase>>,
}

impl MemoryLocalCases {
    pub fn with(cases: Vec<LocalCase>) -> Self {
        Self { cases: Mutex::new(cases) }
    }
}

impl LocalCaseStore for MemoryLocalCases {
    fn insert_if_new(&self, case: &LocalCase) -> Result<Insertion, EvalError> {
        let mut cases = self.cases.lock().unwrap();
        if let Some(existing) = cases.iter().find(|c| c.dedupe_key == case.dedupe_key) {
            return Ok(Insertion::Duplicate { existing_id: existing.id.clone() });
        }
        if cases.iter().any(|c| c.id == case.id) {
            return Err(EvalError::InvalidInput(format!("local case '{}' already exists", case.id)));
        }
        cases.push(case.clone());
        Ok(Insertion::Inserted)
    }

    fn list(&self, filter: &LocalCaseFilter) -> Result<Vec<LocalCase>, EvalError> {
        let cases = self.cases.lock().unwrap();
        Ok(cases
            .iter()
            .filter(|c| filter.repo_name.as_ref().is_none_or(|repo| *repo == c.repo_name))
            .filter(|c| filter.status.is_none_or(|status| status == c.status))
            .cloned()
            .collect())
    }

    fn get(&self, id: &str) -> Result<Option<LocalCase>, EvalError> {
        Ok(self.cases.lock().unwrap().iter().find(|c| c.id == id).cloned())
    }

    fn set_status(&self, id: &str, status: LocalCaseStatus) -> Result<bool, EvalError> {
        let mut cases = self.cases.lock().unwrap();
        let Some(case) = cases.iter_mut().find(|c| c.id == id) else { return Ok(false) };
        case.status = status;
        Ok(true)
    }

    fn delete(&self, id: &str) -> Result<bool, EvalError> {
        let mut cases = self.cases.lock().unwrap();
        let before = cases.len();
        cases.retain(|c| c.id != id);
        Ok(cases.len() != before)
    }
}

#[derive(Default)]
pub struct FakeCommits {
    unavailable: Vec<String>,
}

impl FakeCommits {
    pub fn missing(commits: &[&str]) -> Self {
        Self { unavailable: commits.iter().map(ToString::to_string).collect() }
    }
}

impl CommitWorkspace for FakeCommits {
    fn materialize<'a>(&'a self, case: &'a LocalCase) -> BoxFuture<'a, Result<MaterializedRepo, EvalError>> {
        Box::pin(async move {
            if self.unavailable.contains(&case.head_commit) {
                return Err(EvalError::CommitUnavailable(format!("commit {} is gone", case.head_commit)));
            }
            Ok(MaterializedRepo {
                root: PathBuf::from("/repo"),
                base: "base-sha".into(),
                head: "head-sha".into(),
                lease: Box::new(()),
            })
        })
    }
}
