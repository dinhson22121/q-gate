use super::ports::{CodeReviewer, RequirementsInput, ReviewerError};
use crate::domain::change_set::{ChangeSet, FileChange, normalize_path};
use crate::domain::report::TokenUsage;
use crate::domain::requirements::{
    CriterionAssessment, CriterionStatus, Requirements, RequirementsReport, verify_assessments,
};

pub const MAX_RETRY_CRITERIA: usize = 10;

pub struct CriteriaRetry {
    pub report: RequirementsReport,
    pub usage: TokenUsage,
    pub cost_usd: Option<f64>,
    pub note: Option<String>,
}

impl CriteriaRetry {
    fn unchanged(report: RequirementsReport, note: Option<String>) -> Self {
        Self { report, usage: TokenUsage::default(), cost_usd: None, note }
    }
}

fn is_retryable(assessment: &CriterionAssessment) -> bool {
    assessment.status == CriterionStatus::Unclear && assessment.reason.is_some_and(|r| r.is_retryable())
}

fn retry_subset(report: &RequirementsReport) -> Requirements {
    let ids: Vec<&str> = report
        .assessments
        .iter()
        .filter(|a| is_retryable(a))
        .take(MAX_RETRY_CRITERIA)
        .map(|a| a.criterion_id.as_str())
        .collect();
    let criteria = report.requirements.criteria.iter().filter(|c| ids.contains(&c.id.as_str())).cloned().collect();
    Requirements { criteria, ..report.requirements.clone() }
}

fn retry_files(changes: &ChangeSet, report: &RequirementsReport, subset: &Requirements) -> Vec<FileChange> {
    let mut pointed: Vec<&str> = Vec::new();
    for criterion in &subset.criteria {
        let matched: Vec<&str> = report
            .assessments
            .iter()
            .filter(|a| a.criterion_id == criterion.id)
            .flat_map(|a| a.evidence.iter().map(|e| normalize_path(&e.file)))
            .filter(|path| changes.files.iter().any(|f| normalize_path(&f.path) == *path))
            .collect();
        if matched.is_empty() {
            return changes.files.clone();
        }
        pointed.extend(matched);
    }
    changes.files.iter().filter(|f| pointed.contains(&normalize_path(&f.path))).cloned().collect()
}

pub async fn retry_unverified<R: CodeReviewer>(
    reviewer: &R,
    changes: &ChangeSet,
    report: RequirementsReport,
    clarifications: &[(String, String)],
) -> Result<CriteriaRetry, ReviewerError> {
    let subset = retry_subset(&report);
    if subset.criteria.is_empty() {
        return Ok(CriteriaRetry::unchanged(report, None));
    }
    let relevant: Vec<(String, String)> =
        clarifications.iter().filter(|(id, _)| subset.criteria.iter().any(|c| &c.id == id)).cloned().collect();
    let files = retry_files(changes, &report, &subset);
    let input = RequirementsInput { files: &files, requirements: &subset, clarifications: &relevant, expanded: true };
    let count = subset.criteria.len();
    let output = match reviewer.assess_requirements(input).await {
        Ok(output) => output,
        Err(error) if error.is_fatal() => return Err(error),
        Err(error) => {
            let note = format!("retry of {count} unverifiable criteria with full-file context failed: {error}");
            return Ok(CriteriaRetry::unchanged(report, Some(note)));
        }
    };
    let rechecked = verify_assessments(changes, subset, output.assessments).assessments;
    let resolved = rechecked.iter().filter(|a| a.status != CriterionStatus::Unclear).count();
    let note = format!("retried {count} unverifiable criteria with full-file context; {resolved} resolved");
    Ok(CriteriaRetry {
        report: merge_retried(report, rechecked),
        usage: output.usage,
        cost_usd: output.cost_usd,
        note: Some(note),
    })
}

fn merge_retried(mut report: RequirementsReport, rechecked: Vec<CriterionAssessment>) -> RequirementsReport {
    for fresh in rechecked {
        if let Some(slot) = report.assessments.iter_mut().find(|a| a.criterion_id == fresh.criterion_id) {
            *slot = CriterionAssessment { retried: true, ..fresh };
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::application::ports::{AssessmentOutput, ReviewInput, ReviewerOutput};
    use crate::domain::change_set::fixtures::{added, file};
    use crate::domain::requirements::{AcceptanceCriterion, EvidenceRef};
    use crate::domain::unverifiable::UnverifiableReason;

    type AssessCall = (Vec<String>, bool, Vec<String>, Vec<String>);

    struct Scripted {
        answer: Mutex<Option<Result<AssessmentOutput, ReviewerError>>>,
        seen: Mutex<Vec<AssessCall>>,
    }

    impl Scripted {
        fn new(answer: Result<AssessmentOutput, ReviewerError>) -> Self {
            Self { answer: Mutex::new(Some(answer)), seen: Mutex::new(Vec::new()) }
        }
    }

    impl CodeReviewer for Scripted {
        async fn review(&self, _input: ReviewInput<'_>) -> Result<ReviewerOutput, ReviewerError> {
            Ok(ReviewerOutput::default())
        }

        async fn assess_requirements(&self, input: RequirementsInput<'_>) -> Result<AssessmentOutput, ReviewerError> {
            let ids = input.requirements.criteria.iter().map(|c| c.id.clone()).collect();
            let notes = input.clarifications.iter().map(|(id, _)| id.clone()).collect();
            let files = input.files.iter().map(|f| f.path.clone()).collect();
            self.seen.lock().unwrap().push((ids, input.expanded, notes, files));
            self.answer.lock().unwrap().take().expect("one call")
        }
    }

    fn changes() -> ChangeSet {
        ChangeSet {
            files: vec![file("a.go", 1, vec![added(1, "total := compute(1)")], Some("total := compute(1)\n"))],
            notes: Vec::new(),
        }
    }

    fn report(reasons: &[(&str, CriterionStatus, Option<UnverifiableReason>)]) -> RequirementsReport {
        let criteria = reasons.iter().map(|(id, _, _)| AcceptanceCriterion::new(*id, "t")).collect();
        let assessments = reasons
            .iter()
            .map(|(id, status, reason)| CriterionAssessment {
                criterion_id: (*id).into(),
                status: *status,
                explanation: "first".into(),
                evidence: Vec::new(),
                reason: *reason,
                retried: false,
                human: None,
            })
            .collect();
        RequirementsReport {
            requirements: Requirements { key: "K-1".into(), title: "t".into(), url: None, criteria },
            assessments,
        }
    }

    fn met(id: &str) -> CriterionAssessment {
        CriterionAssessment {
            criterion_id: id.into(),
            status: CriterionStatus::Met,
            explanation: "found it".into(),
            evidence: vec![EvidenceRef { file: "a.go".into(), line: 1, quote: "total := compute(1)".into() }],
            reason: None,
            retried: false,
            human: None,
        }
    }

    fn mixed() -> RequirementsReport {
        report(&[
            ("AC-1", CriterionStatus::Unclear, Some(UnverifiableReason::NeedsContext)),
            ("AC-2", CriterionStatus::Unclear, Some(UnverifiableReason::AmbiguousRequirement)),
            ("AC-3", CriterionStatus::Met, None),
            ("AC-4", CriterionStatus::Unclear, Some(UnverifiableReason::NoEvidence)),
        ])
    }

    #[tokio::test]
    async fn retries_only_retryable_unclear_criteria_and_marks_them_retried() {
        let reviewer = Scripted::new(Ok(AssessmentOutput {
            assessments: vec![met("AC-1")],
            usage: TokenUsage { input_tokens: 5, ..TokenUsage::default() },
            cost_usd: Some(0.2),
        }));
        let clarifications = vec![("AC-1".to_string(), "x".to_string()), ("AC-2".to_string(), "y".to_string())];

        let retry = retry_unverified(&reviewer, &changes(), mixed(), &clarifications).await.unwrap();

        assert_eq!(
            *reviewer.seen.lock().unwrap(),
            vec![(vec!["AC-1".into(), "AC-4".into()], true, vec!["AC-1".into()], vec!["a.go".into()])]
        );
        let statuses: Vec<_> = retry.report.assessments.iter().map(|a| (a.status, a.retried)).collect();
        assert_eq!(
            statuses,
            vec![
                (CriterionStatus::Met, true),
                (CriterionStatus::Unclear, false),
                (CriterionStatus::Met, false),
                (CriterionStatus::Unclear, true),
            ]
        );
        assert_eq!(retry.report.assessments[3].reason, Some(UnverifiableReason::NotAssessed));
        assert_eq!(retry.usage.input_tokens, 5);
        assert_eq!(retry.cost_usd, Some(0.2));
        assert_eq!(retry.note.as_deref(), Some("retried 2 unverifiable criteria with full-file context; 1 resolved"));
    }

    #[tokio::test]
    async fn retry_sends_only_the_files_the_retried_criteria_point_to() {
        let reviewer = Scripted::new(Ok(AssessmentOutput::default()));
        let changes = ChangeSet {
            files: vec![
                file("a.go", 1, vec![added(1, "total := compute(1)")], Some("total := compute(1)\n")),
                file("b.go", 1, vec![added(1, "export()")], Some("export()\n")),
                file("c.go", 1, vec![added(1, "other()")], Some("other()\n")),
            ],
            notes: Vec::new(),
        };
        let mut pointed = report(&[("AC-1", CriterionStatus::Unclear, Some(UnverifiableReason::NeedsContext))]);
        pointed.assessments[0].evidence = vec![EvidenceRef { file: "b.go".into(), line: 1, quote: "export()".into() }];

        retry_unverified(&reviewer, &changes, pointed, &[]).await.unwrap();

        assert_eq!(reviewer.seen.lock().unwrap()[0].3, vec!["b.go".to_string()]);
    }

    #[tokio::test]
    async fn retry_falls_back_to_all_files_when_one_criterion_points_nowhere() {
        let reviewer = Scripted::new(Ok(AssessmentOutput::default()));
        let changes = ChangeSet {
            files: vec![
                file("a.go", 1, vec![added(1, "total := compute(1)")], Some("total := compute(1)\n")),
                file("b.go", 1, vec![added(1, "export()")], Some("export()\n")),
            ],
            notes: Vec::new(),
        };
        let mut mixed_pointers = report(&[
            ("AC-1", CriterionStatus::Unclear, Some(UnverifiableReason::NeedsContext)),
            ("AC-2", CriterionStatus::Unclear, Some(UnverifiableReason::NoEvidence)),
        ]);
        mixed_pointers.assessments[0].evidence =
            vec![EvidenceRef { file: "b.go".into(), line: 1, quote: "export()".into() }];

        retry_unverified(&reviewer, &changes, mixed_pointers, &[]).await.unwrap();

        assert_eq!(reviewer.seen.lock().unwrap()[0].3, vec!["a.go".to_string(), "b.go".to_string()]);
    }

    #[tokio::test]
    async fn retry_matches_normalized_paths_and_falls_back_when_none_match_a_file() {
        let changes = ChangeSet {
            files: vec![
                file("a.go", 1, vec![added(1, "total := compute(1)")], Some("total := compute(1)\n")),
                file("b.go", 1, vec![added(1, "export()")], Some("export()\n")),
            ],
            notes: Vec::new(),
        };
        let reviewer = Scripted::new(Ok(AssessmentOutput::default()));
        let mut prefixed = report(&[("AC-1", CriterionStatus::Unclear, Some(UnverifiableReason::NeedsContext))]);
        prefixed.assessments[0].evidence =
            vec![EvidenceRef { file: "./b.go".into(), line: 1, quote: "export()".into() }];
        retry_unverified(&reviewer, &changes, prefixed, &[]).await.unwrap();
        assert_eq!(reviewer.seen.lock().unwrap()[0].3, vec!["b.go".to_string()]);

        let reviewer = Scripted::new(Ok(AssessmentOutput::default()));
        let mut made_up = report(&[("AC-1", CriterionStatus::Unclear, Some(UnverifiableReason::NeedsContext))]);
        made_up.assessments[0].evidence = vec![EvidenceRef { file: "gone.go".into(), line: 1, quote: "x".into() }];
        retry_unverified(&reviewer, &changes, made_up, &[]).await.unwrap();
        assert_eq!(reviewer.seen.lock().unwrap()[0].3, vec!["a.go".to_string(), "b.go".to_string()]);
    }

    #[tokio::test]
    async fn nothing_retryable_makes_no_call() {
        let reviewer = Scripted::new(Err(ReviewerError::Truncated));
        let only_ambiguous =
            report(&[("AC-1", CriterionStatus::Unclear, Some(UnverifiableReason::AmbiguousRequirement))]);

        let retry = retry_unverified(&reviewer, &changes(), only_ambiguous.clone(), &[]).await.unwrap();

        assert!(reviewer.seen.lock().unwrap().is_empty());
        assert_eq!(retry.report, only_ambiguous);
        assert_eq!(retry.note, None);
    }

    #[tokio::test]
    async fn non_fatal_failure_keeps_the_originals_and_notes_it() {
        let reviewer = Scripted::new(Err(ReviewerError::Unavailable("down".into())));

        let retry = retry_unverified(&reviewer, &changes(), mixed(), &[]).await.unwrap();

        assert_eq!(retry.report, mixed());
        assert!(retry.note.unwrap().contains("failed"));
        assert_eq!(retry.usage, TokenUsage::default());
    }

    #[tokio::test]
    async fn fatal_failure_propagates() {
        let reviewer = Scripted::new(Err(ReviewerError::RateLimited("limit".into())));
        let error = retry_unverified(&reviewer, &changes(), mixed(), &[]).await.err();
        assert_eq!(error, Some(ReviewerError::RateLimited("limit".into())));
    }

    #[tokio::test]
    async fn retries_at_most_the_configured_number_of_criteria() {
        let many: Vec<_> = (0..MAX_RETRY_CRITERIA + 3).map(|i| format!("AC-{i}")).collect();
        let rows: Vec<_> = many
            .iter()
            .map(|id| (id.as_str(), CriterionStatus::Unclear, Some(UnverifiableReason::ToolError)))
            .collect();
        let reviewer = Scripted::new(Ok(AssessmentOutput::default()));

        retry_unverified(&reviewer, &changes(), report(&rows), &[]).await.unwrap();

        assert_eq!(reviewer.seen.lock().unwrap()[0].0.len(), MAX_RETRY_CRITERIA);
    }
}
