use std::fmt::Write as _;

use owo_colors::OwoColorize;
use serde_json::json;

use qgate_handoff::domain::text::{human_label, reason_label, subject_label};
use qgate_review::application::{
    CheckOutcome, CheckResult, Confidence, CriterionStatus, Finding, RequirementsReport, ReviewReport, Severity,
};

const STYLE_CODES: [&str; 7] =
    ["\u{1b}[0m", "\u{1b}[1m", "\u{1b}[2m", "\u{1b}[31m", "\u{1b}[32m", "\u{1b}[33m", "\u{1b}[39m"];
const CHECK_TAIL_LINES: usize = 10;
const TOKENS_PER_THOUSAND: f64 = 1000.0;

#[derive(Debug, Clone, Copy)]
pub struct DisplayFilter {
    pub min_severity: Severity,
    pub min_confidence: Confidence,
}

pub struct TerminalView<'a> {
    pub report: &'a ReviewReport,
    pub filter: DisplayFilter,
    pub ticket_note: Option<&'a str>,
    pub color: bool,
}

pub fn render_json(report: &ReviewReport, ticket_note: Option<&str>, run_id: Option<i64>) -> String {
    let value = json!({ "report": report, "ticket_note": ticket_note, "run_id": run_id });
    serde_json::to_string_pretty(&value).unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"))
}

pub fn render_terminal(view: &TerminalView<'_>) -> String {
    let mut out = String::new();
    let report = view.report;
    let _ = writeln!(
        out,
        "{} reviewed {} file(s), {} skipped",
        paint("qgate:", Tone::Bold, view.color),
        report.files_reviewed.len(),
        report.skipped.len()
    );
    render_requirements(&mut out, report.requirements.as_ref(), view);
    render_checks(&mut out, &report.checks, view.color);
    render_findings(&mut out, view);
    render_unverifiable(&mut out, report, view.color);
    render_notes(&mut out, &report.notes, view.color);
    render_skipped(&mut out, report);
    render_verdict(&mut out, report, view.color);
    terminal_safe(&out, view.color)
}

pub fn terminal_safe(text: &str, color: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(next) = rest.chars().next() {
        let style = STYLE_CODES.iter().find(|code| color && rest.starts_with(**code));
        if let Some(code) = style {
            out.push_str(code);
            rest = &rest[code.len()..];
            continue;
        }
        if !next.is_control() || matches!(next, '\n' | '\t') {
            out.push(next);
        }
        rest = &rest[next.len_utf8()..];
    }
    out
}

fn render_requirements(out: &mut String, requirements: Option<&RequirementsReport>, view: &TerminalView<'_>) {
    if let Some(note) = view.ticket_note {
        let _ = writeln!(out, "\n{} {note}", paint("Acceptance criteria:", Tone::Bold, view.color));
    }
    let Some(req) = requirements else { return };
    let _ = writeln!(
        out,
        "\n{} {} {}",
        paint("Acceptance criteria", Tone::Bold, view.color),
        req.requirements.key,
        req.requirements.title
    );
    for (criterion, assessment) in req.requirements.criteria.iter().zip(&req.assessments) {
        let (symbol, tone) = match assessment.status {
            CriterionStatus::Met => ("✔ met     ", Tone::Good),
            CriterionStatus::NotMet => ("✘ not met ", Tone::Bad),
            CriterionStatus::Unclear => ("? unclear ", Tone::Warn),
        };
        let advisory = if criterion.inferred { " (inferred, advisory)" } else { "" };
        let human = assessment.human.map(|m| format!(" [{}]", human_label(m))).unwrap_or_default();
        let _ =
            writeln!(out, "  {} {} {}{advisory}{human}", paint(symbol, tone, view.color), criterion.id, criterion.text);
        let _ = writeln!(out, "      {}", assessment.explanation);
        for evidence in &assessment.evidence {
            let _ = writeln!(out, "      {}:{}  {}", evidence.file, evidence.line, evidence.quote.trim());
        }
    }
}

fn render_checks(out: &mut String, checks: &[CheckResult], color: bool) {
    if checks.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{}", paint("Checks", Tone::Bold, color));
    for check in checks {
        let (symbol, tone) = match check.outcome {
            CheckOutcome::Passed => ("✔", Tone::Good),
            CheckOutcome::Failed | CheckOutcome::TimedOut | CheckOutcome::Error => {
                if check.required {
                    ("✘", Tone::Bad)
                } else {
                    ("!", Tone::Warn)
                }
            }
        };
        let optional = if check.required { "" } else { " (optional)" };
        let _ = writeln!(
            out,
            "  {} {}{optional}  {:?}  {:.1}s",
            paint(symbol, tone, color),
            check.name,
            check.outcome,
            check.duration_ms as f64 / 1000.0
        );
        if check.outcome != CheckOutcome::Passed {
            let lines: Vec<&str> = check.output_tail.lines().collect();
            for line in &lines[lines.len().saturating_sub(CHECK_TAIL_LINES)..] {
                let _ = writeln!(out, "      {line}");
            }
        }
    }
}

fn render_findings(out: &mut String, view: &TerminalView<'_>) {
    let report = view.report;
    let visible: Vec<(usize, &Finding)> = report
        .findings
        .iter()
        .enumerate()
        .filter(|(i, f)| {
            report.gate.blocking.contains(i)
                || (f.severity >= view.filter.min_severity && f.confidence >= view.filter.min_confidence)
        })
        .collect();
    if !visible.is_empty() {
        let _ = writeln!(out, "\n{}", paint("Findings", Tone::Bold, view.color));
    }
    let mut current_file = "";
    for (index, finding) in &visible {
        if finding.file != current_file {
            current_file = &finding.file;
            let _ = writeln!(out, "  {}", paint(current_file, Tone::Bold, view.color));
        }
        render_finding(out, finding, report.gate.blocking.contains(index), view.color);
    }
    let hidden = report.findings.len() - visible.len();
    if hidden > 0 {
        let _ = writeln!(
            out,
            "  ({hidden} lower-severity/confidence finding(s) hidden; see --format json or the dashboard)"
        );
    }
}

fn render_finding(out: &mut String, finding: &Finding, blocking: bool, color: bool) {
    let tone = match finding.severity {
        Severity::Critical => Tone::Bad,
        Severity::Major => Tone::Warn,
        Severity::Minor | Severity::Info => Tone::Dim,
    };
    let label = finding.severity.as_str().to_uppercase();
    let blocking = if blocking { paint(" BLOCKING", Tone::Bad, color) } else { String::new() };
    let _ = writeln!(
        out,
        "    {} L{} {} [{}, {} confidence]{blocking}",
        paint(&label, tone, color),
        finding.line,
        finding.title,
        finding.category,
        finding.confidence
    );
    let _ = writeln!(out, "      {}", finding.explanation);
    for line in finding.evidence.lines() {
        let _ = writeln!(out, "      │ {line}");
    }
    if let Some(demotion) = finding.demoted {
        let _ = writeln!(out, "      demoted: {}", demotion.describe());
    }
    if finding.feedback.is_some() {
        let _ = writeln!(out, "      dismissed: by user");
    }
    if let Some(r) = &finding.reproduce {
        let _ = writeln!(out, "      reproduce: {} → expected {}, got {}", r.input, r.expected, r.actual);
        if let Some(command) = &r.command {
            let _ = writeln!(out, "      run: {command}");
        }
    }
    if let Some(suggestion) = &finding.suggestion {
        let _ = writeln!(out, "      fix: {suggestion}");
    }
}

fn render_unverifiable(out: &mut String, report: &ReviewReport, color: bool) {
    if report.unverifiable.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{}", paint("Couldn't verify", Tone::Bold, color));
    for item in &report.unverifiable {
        let retried = if item.retried { ", retried" } else { "" };
        let head = format!("{} {} ({}{retried})", subject_label(item.subject), item.id, reason_label(item.reason));
        let _ = writeln!(out, "  {} {head}", paint("?", Tone::Warn, color));
        if !item.detail.trim().is_empty() {
            let _ = writeln!(out, "      {}", item.detail.trim());
        }
        let _ = writeln!(out, "      -> {}", item.remedy);
    }
}

fn render_notes(out: &mut String, notes: &[String], color: bool) {
    if notes.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{}", paint("Notes", Tone::Bold, color));
    for note in notes {
        let _ = writeln!(out, "  {note}");
    }
}

fn render_skipped(out: &mut String, report: &ReviewReport) {
    for skipped in &report.skipped {
        let _ = writeln!(out, "  skipped {} ({})", skipped.path, skipped.reason.describe());
    }
    if !report.rejected.is_empty() {
        let _ = writeln!(
            out,
            "  {} unverified finding(s) dropped: the quoted code was not found in the change",
            report.rejected.len()
        );
    }
}

fn render_verdict(out: &mut String, report: &ReviewReport, color: bool) {
    let gate = &report.gate;
    let mut reasons = Vec::new();
    if !gate.blocking.is_empty() {
        reasons.push(format!("{} blocking finding(s)", gate.blocking.len()));
    }
    if !gate.unmet_criteria.is_empty() {
        reasons.push(format!("unmet criteria: {}", gate.unmet_criteria.join(", ")));
    }
    if !gate.failed_checks.is_empty() {
        reasons.push(format!("failed checks: {}", gate.failed_checks.join(", ")));
    }
    if gate.incomplete {
        reasons.push("review incomplete (some files could not be reviewed)".into());
    }
    if !gate.failed_tests.is_empty() {
        reasons.push(format!("generated tests failed: {}", gate.failed_tests.join(", ")));
    }
    if !gate.rule_violations.is_empty() {
        reasons.push(format!("architecture rules violated: {}", gate.rule_violations.join(", ")));
    }
    if !gate.design_mismatches.is_empty() {
        reasons.push(format!("design mismatches: {}", gate.design_mismatches.join(", ")));
    }
    if !gate.passed && !gate.reasons.is_empty() {
        reasons = gate.reasons.clone();
    } else if !gate.passed && reasons.is_empty() {
        reasons.push("reason not recorded (run from an older version)".to_string());
    }
    let verdict = if gate.passed {
        paint("PASSED", Tone::Good, color)
    } else {
        format!("{} — {}", paint("FAILED", Tone::Bad, color), reasons.join("; "))
    };
    let _ = writeln!(out, "\nGate: {verdict}");
    if !gate.advisory_tests.is_empty() {
        let line = format!(
            "Advisory: {} generated test(s) not verified (not blocking): {}",
            gate.advisory_tests.len(),
            gate.advisory_tests.join(", ")
        );
        let _ = writeln!(out, "{}", paint(&line, Tone::Warn, color));
    }
    if !gate.unverified_criteria.is_empty() {
        let line = format!(
            "Advisory: {} criterion(s) not verified (not blocking): {}",
            gate.unverified_criteria.len(),
            gate.unverified_criteria.join(", ")
        );
        let _ = writeln!(out, "{}", paint(&line, Tone::Warn, color));
    }
    if report.is_incomplete() {
        let _ = writeln!(
            out,
            "{}",
            paint("Warning: some files could not be reviewed (see skipped above).", Tone::Warn, color)
        );
    }
    let usage = &report.usage;
    let cost = report.estimated_cost_usd.map(|c| format!(" · est. ${c:.2}")).unwrap_or_default();
    let _ = writeln!(
        out,
        "Tokens: {:.1}k in / {:.1}k out (cache read {:.1}k){cost}",
        usage.input_tokens as f64 / TOKENS_PER_THOUSAND,
        usage.output_tokens as f64 / TOKENS_PER_THOUSAND,
        usage.cache_read_tokens as f64 / TOKENS_PER_THOUSAND
    );
}

#[derive(Clone, Copy)]
enum Tone {
    Bold,
    Good,
    Bad,
    Warn,
    Dim,
}

fn paint(text: &str, tone: Tone, color: bool) -> String {
    if !color {
        return text.to_string();
    }
    match tone {
        Tone::Bold => text.bold().to_string(),
        Tone::Good => text.green().bold().to_string(),
        Tone::Bad => text.red().bold().to_string(),
        Tone::Warn => text.yellow().to_string(),
        Tone::Dim => text.dimmed().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qgate_review::application::{AcceptanceCriterion, Category, Requirements, TokenUsage};
    use qgate_review::domain::finding::FindingSource;
    use qgate_review::domain::gate::GateDecision;
    use qgate_review::domain::requirements::CriterionAssessment;

    fn finding(severity: Severity, confidence: Confidence) -> Finding {
        Finding {
            file: "api.go".into(),
            line: 42,
            severity,
            category: Category::Security,
            confidence,
            title: "SQL built from input".into(),
            explanation: "id is concatenated".into(),
            evidence: "q := \"SELECT \" + id".into(),
            suggestion: Some("use placeholders".into()),
            prevention_rule: None,
            source: FindingSource::Llm,
            reproduce: None,
            demoted: None,
            feedback: None,
        }
    }

    fn report() -> ReviewReport {
        ReviewReport {
            files_reviewed: vec!["api.go".into()],
            skipped: vec![],
            findings: vec![finding(Severity::Critical, Confidence::High), finding(Severity::Info, Confidence::Low)],
            rejected: vec![],
            requirements: Some(RequirementsReport {
                requirements: Requirements {
                    key: "SHOP-7".into(),
                    title: "Export".into(),
                    url: None,
                    criteria: vec![AcceptanceCriterion::new("AC-1", "Export CSV")],
                },
                assessments: vec![CriterionAssessment {
                    criterion_id: "AC-1".into(),
                    status: CriterionStatus::NotMet,
                    explanation: "no export endpoint".into(),
                    evidence: vec![],
                    reason: None,
                    retried: false,
                    human: None,
                }],
            }),
            checks: vec![CheckResult {
                name: "unit".into(),
                required: true,
                outcome: CheckOutcome::Failed,
                exit_code: Some(1),
                duration_ms: 1500,
                output_tail: "--- FAIL: TestExport".into(),
            }],
            agents: None,
            ticket: None,
            gate: GateDecision {
                passed: false,
                blocking: vec![0],
                unmet_criteria: vec!["AC-1".into()],
                failed_checks: vec!["unit".into()],
                incomplete: false,
                ..GateDecision::default()
            },
            usage: TokenUsage { input_tokens: 12_300, output_tokens: 2_100, ..TokenUsage::default() },
            estimated_cost_usd: Some(0.09),
            audited: false,
            notes: Vec::new(),
            unverifiable: Vec::new(),
            settings: None,
            included_commits: Vec::new(),
        }
    }

    #[test]
    fn terminal_output_shows_criteria_checks_blocking_findings_and_verdict() {
        let report = report();
        let view = TerminalView {
            report: &report,
            filter: DisplayFilter { min_severity: Severity::Minor, min_confidence: Confidence::Medium },
            ticket_note: None,
            color: false,
        };
        let text = render_terminal(&view);
        assert!(text.contains("✘ not met  AC-1 Export CSV"));
        assert!(text.contains("--- FAIL: TestExport"));
        assert!(text.contains("CRITICAL L42 SQL built from input [security, high confidence] BLOCKING"));
        assert!(text.contains("1 lower-severity/confidence finding(s) hidden"));
        assert!(text.contains("FAILED — 1 blocking finding(s); unmet criteria: AC-1; failed checks: unit"));
        assert!(text.contains("est. $0.09"));
        assert!(!text.contains('\u{1b}'), "no ANSI codes without color");
    }

    #[test]
    fn terminal_control_sequences_from_a_repository_are_removed() {
        let text = "a\u{1b}[2Jb\u{1b}]0;title\u{7}c\rd\u{9b}8me\n\tf";
        assert_eq!(terminal_safe(text, true), "a[2Jb]0;titlecd8me\n\tf");
        for tone in [Tone::Bold, Tone::Good, Tone::Bad, Tone::Warn, Tone::Dim] {
            let painted = paint("ok", tone, true);
            assert_eq!(terminal_safe(&painted, true), painted);
            assert!(!terminal_safe(&painted, false).contains('\u{1b}'));
        }
    }

    #[test]
    fn terminal_output_labels_inferred_criteria_as_advisory() {
        let mut report = report();
        report.requirements.as_mut().unwrap().requirements.criteria[0] =
            AcceptanceCriterion::inferred("AC-1", "Export CSV");
        let view = TerminalView {
            report: &report,
            filter: DisplayFilter { min_severity: Severity::Minor, min_confidence: Confidence::Medium },
            ticket_note: None,
            color: false,
        };
        assert!(render_terminal(&view).contains("AC-1 Export CSV (inferred, advisory)"));
    }

    fn plain_view(report: &ReviewReport) -> String {
        render_terminal(&TerminalView {
            report,
            filter: DisplayFilter { min_severity: Severity::Minor, min_confidence: Confidence::Medium },
            ticket_note: None,
            color: false,
        })
    }

    #[test]
    fn terminal_output_shows_report_notes_only_when_there_are_any() {
        let mut report = report();
        assert!(!plain_view(&report).contains("Notes"));
        report.notes = vec!["the findings were not audited: down".into()];
        assert!(plain_view(&report).contains("\nNotes\n  the findings were not audited: down\n"));
    }

    #[test]
    fn terminal_output_lists_what_could_not_be_verified_with_remedies() {
        use qgate_review::application::{Unverifiable, UnverifiableReason, UnverifiableSubject};
        let mut report = report();
        report.unverifiable = vec![Unverifiable {
            subject: UnverifiableSubject::Criterion,
            id: "AC-1".into(),
            reason: UnverifiableReason::NoEvidence,
            detail: "nothing cited".into(),
            retried: true,
            remedy: "Point the change at concrete code".into(),
        }];
        report.gate.unverified_criteria = vec!["AC-1".into()];
        let text = plain_view(&report);
        assert!(text.contains("Couldn't verify"));
        assert!(text.contains("criterion AC-1 (no evidence, retried)"));
        assert!(text.contains("nothing cited"));
        assert!(text.contains("-> Point the change at concrete code"));
        assert!(text.contains("Advisory: 1 criterion(s) not verified (not blocking): AC-1"));
    }

    #[test]
    fn terminal_output_omits_the_unverifiable_block_when_empty() {
        assert!(!plain_view(&report()).contains("Couldn't verify"));
    }

    #[test]
    fn terminal_output_tags_human_marked_criteria() {
        use qgate_review::application::HumanMark;
        let mut report = report();
        report.requirements.as_mut().unwrap().assessments[0].human = Some(HumanMark::VerifiedMet);
        assert!(plain_view(&report).contains("AC-1 Export CSV [human-verified]"));
        report.requirements.as_mut().unwrap().assessments[0].human = Some(HumanMark::NotApplicable);
        assert!(plain_view(&report).contains("[not applicable]"));
    }

    #[test]
    fn terminal_output_marks_dismissed_findings() {
        let mut report = report();
        report.findings[0].feedback = Some(qgate_review::application::FeedbackMark::Dismissed);
        let view = TerminalView {
            report: &report,
            filter: DisplayFilter { min_severity: Severity::Minor, min_confidence: Confidence::Medium },
            ticket_note: None,
            color: false,
        };
        assert!(render_terminal(&view).contains("dismissed: by user"));
    }

    #[test]
    fn terminal_output_shows_reproduce_and_demotion() {
        let mut report = report();
        report.findings[0].reproduce =
            qgate_review::application::Reproduce::new("id=1 OR 1=1", "one row", "all rows", "curl /u?id=1");
        report.findings[0].demoted = Some(qgate_review::application::Demotion::MissingReproduce);
        let view = TerminalView {
            report: &report,
            filter: DisplayFilter { min_severity: Severity::Minor, min_confidence: Confidence::Medium },
            ticket_note: None,
            color: false,
        };
        let text = render_terminal(&view);
        assert!(text.contains("reproduce: id=1 OR 1=1 → expected one row, got all rows"));
        assert!(text.contains("run: curl /u?id=1"));
        assert!(text.contains("demoted: reported as critical without concrete reproduce steps"));
    }

    #[test]
    fn colored_output_contains_ansi_codes() {
        let report = report();
        let view = TerminalView {
            report: &report,
            filter: DisplayFilter { min_severity: Severity::Info, min_confidence: Confidence::Low },
            ticket_note: Some("Jira: unavailable"),
            color: true,
        };
        let text = render_terminal(&view);
        assert!(text.contains('\u{1b}'));
        assert!(text.contains("Jira: unavailable"));
    }

    #[test]
    fn json_wraps_report_with_note_and_run_id() {
        let value: serde_json::Value = serde_json::from_str(&render_json(&report(), Some("n"), Some(3))).unwrap();
        assert_eq!(value["run_id"], 3);
        assert_eq!(value["ticket_note"], "n");
        assert_eq!(value["report"]["gate"]["passed"], false);
    }

    #[test]
    fn terminal_output_renders_recorded_reasons_and_old_row_fallback() {
        let mut r = report();
        r.gate = GateDecision {
            passed: false,
            reasons: vec!["edge-case tests: 1/4 passed, below 80% (inconclusive: S2, S3, S4)".into()],
            ..GateDecision::default()
        };
        let view = TerminalView {
            report: &r,
            filter: DisplayFilter { min_severity: Severity::Minor, min_confidence: Confidence::Medium },
            ticket_note: None,
            color: false,
        };
        let text = render_terminal(&view);
        assert!(text.contains("edge-case tests: 1/4 passed, below 80% (inconclusive: S2, S3, S4)"));

        r.gate = GateDecision { passed: false, ..GateDecision::default() };
        let view_old = TerminalView {
            report: &r,
            filter: DisplayFilter { min_severity: Severity::Minor, min_confidence: Confidence::Medium },
            ticket_note: None,
            color: false,
        };
        let text_old = render_terminal(&view_old);
        assert!(text_old.contains("reason not recorded (run from an older version)"));
    }
}
