use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{StreamExt, stream};

use super::changes::plan_batches;
use super::ports::{CheckRequest, ConventionsError, RuleModel, ViolationDraft};
use super::service::RulebookService;
use crate::domain::evidence::{ChangedFile, quote_in_added_code};
use crate::domain::rulebook::{Rule, RuleStatus};
use crate::domain::scope::{rule_applies, select_rules};
use qgate_review::application::agent_ports::{AgentError, AgentInput, ArchitectureReview, ArchitectureReviewer};
use qgate_review::application::{RuleAssessment, RuleComplianceStatus, RuleViolation, UncheckedFile};
use qgate_review::domain::change_set::FileChange;

const PARALLEL_BATCHES: usize = 3;

pub struct RulebookReviewer {
    service: Arc<RulebookService>,
    use_inferred_rules: bool,
    refresh_days: u32,
}

impl RulebookReviewer {
    pub fn with_service(service: Arc<RulebookService>, use_inferred_rules: bool, refresh_days: u32) -> Self {
        Self { service, use_inferred_rules, refresh_days }
    }

    async fn check(&self, input: &AgentInput<'_>) -> Result<ArchitectureReview, ConventionsError> {
        let plan = plan_batches(input.files);
        let paths = plan.paths();
        if paths.is_empty() {
            return Ok(ArchitectureReview::default());
        }
        let rulebook = self.service.effective(input.repo_root, self.refresh_days).await?;
        let usable: Vec<Rule> =
            rulebook.rules.iter().filter(|r| r.is_usable(self.use_inferred_rules)).cloned().collect();
        let selected = select_rules(&usable, &paths, self.use_inferred_rules);
        if selected.is_empty() {
            return Ok(ArchitectureReview::default());
        }
        let checks: Vec<_> = plan
            .batches
            .iter()
            .map(|batch| check_files(self.service.model(), &usable, self.use_inferred_rules, batch))
            .collect();
        let results: Vec<_> = stream::iter(checks).buffered(PARALLEL_BATCHES).collect().await;

        let mut violations = Vec::new();
        let mut notes = Vec::new();
        let mut missed: BTreeSet<&str> = plan.unchecked.iter().map(String::as_str).collect();
        for (batch, result) in plan.batches.iter().zip(results) {
            match result {
                Ok(found) => violations.extend(found),
                Err(e) => {
                    let note = format!("architecture review failed: {e}");
                    if !notes.contains(&note) {
                        notes.push(note);
                    }
                    missed.extend(batch.iter().map(|f| f.path.as_str()));
                }
            }
        }
        let unchecked = unchecked_files(&selected, missed);
        if !unchecked.is_empty() {
            let names: Vec<&str> = unchecked.iter().map(|f| f.path.as_str()).collect();
            notes.push(format!(
                "architecture rules not fully checked for {} file(s): {}",
                names.len(),
                names.join(", ")
            ));
        }
        let assessments = assess_rules(&selected, &violations, &unchecked);
        Ok(ArchitectureReview { violations, assessments, unchecked, notes })
    }
}

impl RulebookService {
    pub async fn check_rule(&self, rule: &Rule, files: &[FileChange]) -> Result<Vec<RuleViolation>, ConventionsError> {
        let rules = [Rule { status: RuleStatus::Approved, ..rule.clone() }];
        let plan = plan_batches(files);
        if !plan.unchecked.is_empty() {
            return Err(ConventionsError::Model(format!("too large to check: {}", plan.unchecked.join(", "))));
        }
        let mut violations = Vec::new();
        for batch in &plan.batches {
            violations.extend(check_files(self.model(), &rules, false, batch).await?);
        }
        Ok(violations)
    }
}

async fn check_files(
    model: &dyn RuleModel,
    usable: &[Rule],
    use_inferred_rules: bool,
    files: &[ChangedFile],
) -> Result<Vec<RuleViolation>, ConventionsError> {
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let rules = select_rules(usable, &paths, use_inferred_rules);
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let selected: Vec<&str> = rules.iter().map(|r| r.id.as_str()).collect();
    let drafts = model.find_violations(CheckRequest { rules: usable, selected: &selected, files }).await?;
    Ok(ground_violations(&rules, files, drafts))
}

fn unchecked_files(selected: &[&Rule], missed: BTreeSet<&str>) -> Vec<UncheckedFile> {
    missed
        .into_iter()
        .filter_map(|path| {
            let in_scope: Vec<&&Rule> = selected.iter().filter(|rule| rule_applies(rule, &[path])).collect();
            (!in_scope.is_empty()).then(|| UncheckedFile {
                path: path.to_string(),
                approved_rules: in_scope.iter().any(|rule| rule.status == RuleStatus::Approved),
            })
        })
        .collect()
}

fn assess_rules(selected: &[&Rule], violations: &[RuleViolation], unchecked: &[UncheckedFile]) -> Vec<RuleAssessment> {
    let violated: HashSet<&str> = violations.iter().map(|v| v.rule_id.as_str()).collect();
    let unchecked: Vec<&str> = unchecked.iter().map(|f| f.path.as_str()).collect();
    selected
        .iter()
        .filter(|rule| violated.contains(rule.id.as_str()) || unchecked.is_empty() || !rule_applies(rule, &unchecked))
        .map(|rule| RuleAssessment {
            rule_id: rule.id.clone(),
            rule_title: rule.title.clone(),
            status: if violated.contains(rule.id.as_str()) {
                RuleComplianceStatus::Violated
            } else {
                RuleComplianceStatus::Compliant
            },
        })
        .collect()
}

fn ground_violations(rules: &[&Rule], files: &[ChangedFile], drafts: Vec<ViolationDraft>) -> Vec<RuleViolation> {
    drafts
        .into_iter()
        .filter_map(|draft| {
            let rule = rules.iter().find(|rule| rule.id == draft.rule_id.trim())?;
            let path = draft.file.trim().trim_start_matches("./");
            let file = files.iter().find(|f| f.path == path)?;
            if !quote_in_added_code(file, draft.line, &draft.evidence) {
                return None;
            }
            Some(RuleViolation {
                rule_id: rule.id.clone(),
                rule_title: rule.title.clone(),
                approved: rule.status == RuleStatus::Approved,
                file: file.path.clone(),
                line: draft.line,
                evidence: draft.evidence,
                explanation: draft.explanation,
                suggestion: draft.suggestion.filter(|s| !s.trim().is_empty()),
            })
        })
        .collect()
}

impl ArchitectureReviewer for RulebookReviewer {
    fn review<'a>(&'a self, input: &'a AgentInput<'a>) -> BoxFuture<'a, Result<ArchitectureReview, AgentError>> {
        Box::pin(async move { self.check(input).await.map_err(|e| AgentError(e.to_string())) })
    }
}
