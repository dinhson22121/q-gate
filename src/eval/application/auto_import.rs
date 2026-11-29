use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::{MissedTickBehavior, interval};

use super::import::{build_case, default_id};
use super::local_cases::{AddLocalCase, AddOutcome};
use super::ports::{
    AutoImportConfig, AutoImportLedger, Clock, EvalError, MergeCandidate, MergeCandidates, MergeDetector,
    MergeWatchedRepo, MergeWatchedRepos,
};
use crate::eval::domain::case::language_of;
use crate::eval::domain::local_case::{LocalCaseInput, LocalCaseOrigin};
use crate::eval::domain::merge_import::{MergeEvidence, MergeStyle, eligibility, latest_per_branch};

const CANDIDATE_LIMIT: u32 = 200;
const AUTO_ID_PREFIX: &str = "merged-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoImported {
    pub run_id: i64,
    pub branch: String,
    pub style: MergeStyle,
    pub outcome: AddOutcome,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoScan {
    pub imported: Vec<AutoImported>,
    pub errors: Vec<String>,
}

pub struct AutoImportMerged {
    candidates: Arc<dyn MergeCandidates>,
    detector: Arc<dyn MergeDetector>,
    ledger: Arc<dyn AutoImportLedger>,
    add: AddLocalCase,
    clock: Clock,
}

impl AutoImportMerged {
    pub fn new(
        candidates: Arc<dyn MergeCandidates>,
        detector: Arc<dyn MergeDetector>,
        ledger: Arc<dyn AutoImportLedger>,
        add: AddLocalCase,
        clock: Clock,
    ) -> Self {
        Self { candidates, detector, ledger, add, clock }
    }

    pub async fn scan_repo(&self, repo: &MergeWatchedRepo, retention_cap: usize) -> Result<RepoScan, EvalError> {
        let mut scan = RepoScan::default();
        for candidate in self.pending(repo)? {
            let run_id = candidate.run.run_id;
            match self.branch_moved_on(repo, &candidate).await {
                Ok(false) => {}
                Ok(true) => continue,
                Err(e) => {
                    scan.errors.push(format!("run {run_id} ({}): {e}", candidate.branch));
                    continue;
                }
            }
            let evidence = match self
                .detector
                .detect(&repo.path, &candidate.run.commit, &candidate.base_commit, &repo.base_ref)
                .await
            {
                Ok(Some(evidence)) => evidence,
                Ok(None) => continue,
                Err(e) => {
                    scan.errors.push(format!("run {run_id} ({}): {e}", candidate.branch));
                    continue;
                }
            };
            match self.import(repo, &candidate, &evidence, retention_cap) {
                Ok(imported) => scan.imported.push(imported),
                Err(e) => scan.errors.push(format!("run {run_id} ({}): {e}", candidate.branch)),
            }
        }
        Ok(scan)
    }

    async fn branch_moved_on(&self, repo: &MergeWatchedRepo, candidate: &MergeCandidate) -> Result<bool, EvalError> {
        let branch_ref = format!("{}/{}", repo.remote, candidate.branch);
        let tip = self.detector.base_tip(&repo.path, &branch_ref).await?;
        Ok(tip.is_some_and(|tip| tip != candidate.run.commit))
    }

    fn pending(&self, repo: &MergeWatchedRepo) -> Result<Vec<MergeCandidate>, EvalError> {
        let runs = self.candidates.candidates(&repo.path, CANDIDATE_LIMIT)?;
        let keyed = runs.into_iter().map(|c| (c.branch.clone(), c.run.run_id, c)).collect();
        let mut pending = Vec::new();
        for (_, run_id, candidate) in latest_per_branch(keyed) {
            if eligibility(&candidate.facts).is_ok() && !self.ledger.is_recorded(run_id)? {
                pending.push(candidate);
            }
        }
        Ok(pending)
    }

    fn import(
        &self,
        repo: &MergeWatchedRepo,
        candidate: &MergeCandidate,
        evidence: &MergeEvidence,
        retention_cap: usize,
    ) -> Result<AutoImported, EvalError> {
        let run = &candidate.run;
        let id = format!("{AUTO_ID_PREFIX}{}", default_id(run));
        let mut case = build_case(run, id, language_of(&evidence.changed_paths))?;
        case.description = format!(
            "Auto-imported from run {} after {} was merged into {} ({})",
            run.run_id,
            candidate.branch,
            repo.base_ref,
            evidence.style.as_str()
        );
        let input = LocalCaseInput {
            repo_name: run.repo_name.clone(),
            repo_path: run.repo_path.to_string_lossy().into_owned(),
            base_commit: evidence.base_commit.clone(),
            head_commit: run.commit.clone(),
            origin: LocalCaseOrigin::Merged { run_id: run.run_id },
            case,
        };
        let outcome = self.add.execute(input, retention_cap)?;
        let case_id = match &outcome {
            AddOutcome::Added { id, .. } => id.clone(),
            AddOutcome::Duplicate { existing_id } => existing_id.clone(),
        };
        self.ledger.record(run.run_id, &case_id, (self.clock)())?;
        Ok(AutoImported { run_id: run.run_id, branch: candidate.branch.clone(), style: evidence.style, outcome })
    }
}

pub struct WatchMerges {
    importer: AutoImportMerged,
    repos: Arc<dyn MergeWatchedRepos>,
    config: Arc<dyn AutoImportConfig>,
    poll_interval: Duration,
}

pub type BaseTips = HashMap<(PathBuf, String), String>;

impl WatchMerges {
    pub fn new(
        importer: AutoImportMerged,
        repos: Arc<dyn MergeWatchedRepos>,
        config: Arc<dyn AutoImportConfig>,
        poll_interval: Duration,
    ) -> Self {
        Self { importer, repos, config, poll_interval }
    }

    pub async fn run(&self, shutdown: impl Future<Output = ()>) {
        let mut tips = BaseTips::new();
        let mut ticker = interval(self.poll_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return,
                _ = ticker.tick() => {}
            }
            tokio::select! {
                biased;
                () = &mut shutdown => return,
                _ = self.poll(&mut tips) => {}
            }
        }
    }

    pub async fn poll(&self, tips: &mut BaseTips) -> Vec<AutoImported> {
        let settings = self.config.current();
        if !settings.enabled {
            return Vec::new();
        }
        let mut imported = Vec::new();
        for repo in self.repos.list().await {
            let subject = repo.path.display().to_string();
            let tip = match self.importer.detector.base_tip(&repo.path, &repo.base_ref).await {
                Ok(Some(tip)) => tip,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("qgate eval: {subject}: cannot read {}: {e}", repo.base_ref);
                    continue;
                }
            };
            let key = (repo.path.clone(), repo.base_ref.clone());
            if tips.get(&key) == Some(&tip) {
                continue;
            }
            match self.importer.scan_repo(&repo, settings.retention_cap).await {
                Ok(scan) => {
                    report(&subject, &scan);
                    imported.extend(scan.imported);
                    tips.insert(key, tip);
                }
                Err(e) => eprintln!("qgate eval: {subject}: auto-import failed: {e}"),
            }
        }
        imported
    }
}

fn report(subject: &str, scan: &RepoScan) {
    for item in &scan.imported {
        match &item.outcome {
            AddOutcome::Added { id, archived } => {
                let archived =
                    if archived.is_empty() { String::new() } else { format!("; archived {}", archived.join(", ")) };
                eprintln!(
                    "qgate eval: {subject}: {} was merged ({}); stored local case {id} from run {}{archived}",
                    item.branch,
                    item.style.as_str(),
                    item.run_id
                );
            }
            AddOutcome::Duplicate { existing_id } => eprintln!(
                "qgate eval: {subject}: {} was merged; run {} is already local case {existing_id}",
                item.branch, item.run_id
            ),
        }
    }
    for error in &scan.errors {
        eprintln!("qgate eval: {subject}: auto-import skipped {error}");
    }
}

#[cfg(test)]
#[path = "auto_import_tests.rs"]
mod tests;
