use std::path::Path;
use std::process::Command;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::runner::ContextProvenance;
use super::*;
use crate::cli::args::{CaseAction, CaseStatusFilter, CasesArgs};
use qgate_eval::application::{
    BaseFile, CaseRepository, CaseWorkspace, CurrentProvenance, NewCase, ReviewJob, ReviewRunner,
};
use qgate_eval::application::{EvalError, EvalStore, Insertion, LocalCaseFilter, LocalCaseStore};
use qgate_eval::domain::case::parse_case;
use qgate_eval::domain::local_case::{LocalCase, LocalCaseInput, LocalCaseOrigin, LocalCaseStatus};
use qgate_eval::domain::scoring::CaseSource;
use qgate_feedback::application::{FindingFacts, Scope, Verdict};
use qgate_history::application::{RecordRun, ReviewRun};
use qgate_history::domain::fixtures::{at, live_run};
use qgate_llm::{LlmError, Structured, StructuredModel, Usage};
use qgate_settings::application::ServerConfig;
use qgate_settings::infrastructure::{AppPaths, FileStore};

const QUERY_LINE: &str = "db.Query(\"SELECT * FROM users WHERE id=\" + id)";
const CALL_COST_USD: f64 = 0.25;
const PATCH: &str = "diff --git a/main.go b/main.go\n--- a/main.go\n+++ b/main.go\n@@ -1 +1,5 @@\n package main\n+\n+func lookup(db DB, id string) {\n+\tdb.Query(\"SELECT * FROM users WHERE id=\" + id)\n+}\n";
const CASE_TOML: &str = r#"
id = "sqli"
language = "go"

[ticket]
key = "KAN-1"
title = "Lookup"

[[ac]]
text = "lookup exists"
expect = "met"

[[ac]]
text = "audit log exists"
expect = "not_met"

[[expected]]
file = "main.go"
line = 4
category = "security"
"#;

struct ScriptedModel {
    reports_the_bug: bool,
}

impl StructuredModel for ScriptedModel {
    fn structured_json<'a>(
        &'a self,
        _system: &'a str,
        _user_prompt: &'a str,
        schema: &'a Value,
    ) -> BoxFuture<'a, Result<Structured<Value>, LlmError>> {
        let schema_text = schema.to_string();
        let value = if schema_text.contains("criterion_id") {
            assessments()
        } else if schema_text.contains("counter_quote") {
            json!({"audits": [{"index": 0, "verdict": "upheld", "counter_file": "", "counter_line": 0,
                "counter_quote": "", "reason": "real"}]})
        } else if self.reports_the_bug {
            findings()
        } else {
            json!({"findings": []})
        };
        let usage = Usage { input_tokens: 10, output_tokens: 5, ..Usage::default() };
        Box::pin(async move { Ok(Structured { value, usage, cost_usd: CALL_COST_USD }) })
    }
}

fn assessments() -> Value {
    json!({"assessments": [
        {"criterion_id": "KAN-1/AC-1", "status": "met", "explanation": "lookup added",
         "evidence": [{"file": "main.go", "line": 4, "quote": QUERY_LINE}]},
        {"criterion_id": "KAN-1/AC-2", "status": "not_met", "explanation": "no audit log", "evidence": []}
    ]})
}

fn findings() -> Value {
    json!({"findings": [
        {"file": "main.go", "line": 4, "severity": "critical", "category": "security", "confidence": "high",
         "title": "SQL injection", "explanation": "id is concatenated into SQL", "evidence": QUERY_LINE,
         "suggestion": "use a placeholder",
         "prevention_rule": "Build SQL only with bound parameters, never by string concatenation.",
         "rule_scope": "**/*.go",
         "reproduce": {"input": "id = \"1 OR 1=1\"", "expected": "only the row with id 1",
                       "actual": "every row of the table", "command": ""}}
    ]})
}

fn context(dir: &Path, reports_the_bug: bool) -> Arc<AppContext> {
    let store = FileStore::new(dir.join("config/credentials.toml"));
    let mut context = AppContext::new(
        AppPaths::with_dirs(dir.join("config"), dir.join("data")),
        Arc::new(std::sync::RwLock::new(ServerConfig::default())),
        Arc::new(store),
        Arc::new(qgate_settings::infrastructure::SqliteServerConfigStore::open(dir.join("data/qgate.db")).unwrap()),
        Arc::new(|_: &str| None),
    );
    context.model_override = Some(Arc::new(ScriptedModel { reports_the_bug }));
    Arc::new(context)
}

fn write_case(cases: &Path) {
    let repo = FsCaseRepository::new(cases);
    let case = NewCase {
        case: parse_case(CASE_TOML).unwrap(),
        base_files: vec![BaseFile { path: "main.go".into(), bytes: b"package main\n".to_vec() }],
        patch: PATCH.into(),
    };
    repo.write(&case).unwrap();
}

fn run_args(cases: &Path) -> EvalRunArgs {
    EvalRunArgs {
        repo: None,
        cases: Some(cases.to_path_buf()),
        only: Vec::new(),
        runs: 1,
        with_tests: false,
        resume: false,
        baseline: None,
        max_drop: 0.05,
        json: true,
        model: None,
        effort: None,
        config: None,
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn the_runner_reviews_the_case_range_with_its_requirements() {
    let work = tempfile::tempdir().unwrap();
    let cases = work.path().join("cases");
    write_case(&cases);
    let loaded = FsCaseRepository::new(&cases).load("sqli").unwrap();
    let repo = GitWorkspace.materialize(&loaded).await.unwrap();
    let job = ReviewJob {
        repo: repo.root.clone(),
        base: repo.base.clone(),
        head: repo.head.clone(),
        requirements: loaded.case.requirements(),
        ticket: None,
        rule: None,
        with_tests: false,
    };

    let report = CliReviewRunner::new(context(work.path(), true), Config::default()).run(&job).await.unwrap();

    assert_eq!(report.findings.len(), 1);
    assert_eq!((report.findings[0].file.as_str(), report.findings[0].line), ("main.go", 4));
    let requirements = report.requirements.unwrap();
    assert_eq!(requirements.assessments.len(), 2);
    assert!(report.estimated_cost_usd.unwrap() >= CALL_COST_USD - 1e-9);
}

#[tokio::test]
async fn the_runner_reports_review_failures_as_errors() {
    let work = tempfile::tempdir().unwrap();
    let job = ReviewJob {
        repo: work.path().to_path_buf(),
        base: "deadbeef".into(),
        head: "deadbeef".into(),
        requirements: None,
        ticket: None,
        rule: None,
        with_tests: false,
    };

    let error = CliReviewRunner::new(context(work.path(), true), Config::default()).run(&job).await.unwrap_err();

    assert!(matches!(error, EvalError::Runner(_)));
}

#[test]
fn only_a_cases_dir_other_than_the_shipped_ones_is_custom() {
    assert!(!is_custom_cases(None));
    assert!(!is_custom_cases(Some(Path::new(DEFAULT_CASES_DIR))));
    assert!(!is_custom_cases(Some(Path::new(IMAGE_CASES_DIR))));
    assert!(is_custom_cases(Some(Path::new("/tmp/debug-cases"))));
}

#[tokio::test]
async fn an_eval_run_is_scored_stored_and_listed() {
    let work = tempfile::tempdir().unwrap();
    let cases = work.path().join("cases");
    write_case(&cases);
    let context = context(work.path(), true);

    let code = run(context.clone(), run_args(&cases)).await.unwrap();

    assert_eq!(code, ExitCode::from(EXIT_EVAL_OK));
    let stored = open_store(&context).unwrap().latest().unwrap().unwrap();
    assert_eq!(stored.results.len(), 1);
    let score = &stored.results[0];
    assert!(score.expected[0].caught, "the SQL injection finding lands on the expected line");
    assert_eq!(score.criterion_counts().correct, 2);
    assert!(stored.metrics.cost_usd >= CALL_COST_USD - 1e-9);
    assert_eq!(list(&context).unwrap(), ExitCode::from(EXIT_EVAL_OK));
}

#[tokio::test]
async fn a_worse_run_than_the_baseline_exits_with_the_regression_code() {
    let work = tempfile::tempdir().unwrap();
    let cases = work.path().join("cases");
    write_case(&cases);
    let first = run(context(work.path(), true), run_args(&cases)).await.unwrap();
    assert_eq!(first, ExitCode::from(EXIT_EVAL_OK));
    let args = EvalRunArgs { baseline: Some("1".parse().unwrap()), ..run_args(&cases) };

    let same =
        run(context(work.path(), true), EvalRunArgs { baseline: args.baseline, ..run_args(&cases) }).await.unwrap();
    let worse = run(context(work.path(), false), args).await.unwrap();

    assert_eq!(same, ExitCode::from(EXIT_EVAL_OK));
    assert_eq!(worse, ExitCode::from(EXIT_EVAL_REGRESSION));
}

#[tokio::test]
async fn failures_exit_with_the_error_code() {
    let work = tempfile::tempdir().unwrap();
    let cases = work.path().join("cases");
    write_case(&cases);
    let no_baseline =
        EvalArgs { action: None, run: EvalRunArgs { baseline: Some("latest".parse().unwrap()), ..run_args(&cases) } };
    let no_cases = EvalArgs { action: None, run: run_args(&work.path().join("missing")) };

    assert_eq!(eval(context(work.path(), true), no_baseline).await, ExitCode::from(EXIT_EVAL_ERROR));
    assert_eq!(eval(context(work.path(), true), no_cases).await, ExitCode::from(EXIT_EVAL_ERROR));
}

#[tokio::test]
async fn unknown_only_filters_fail_before_any_review() {
    let work = tempfile::tempdir().unwrap();
    let cases = work.path().join("cases");
    write_case(&cases);
    let args = EvalRunArgs { only: vec!["nope".into()], ..run_args(&cases) };

    let error = run(context(work.path(), true), args).await.unwrap_err();

    assert!(error.to_string().contains("nope"));
}

#[tokio::test]
async fn import_run_turns_a_judged_history_run_into_a_case() {
    let work = tempfile::tempdir().unwrap();
    let repo = work.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("main.go"), "package main\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(repo.join("main.go"), "package main\n\nfunc f() {}\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "change"]);
    let sha = git(&repo, &["rev-parse", "HEAD"]);
    let context = context(work.path(), true);
    let repo_path = repo.display().to_string();
    let recorded = ReviewRun { repo_path: repo_path.clone(), commit: Some(sha), ..live_run("shop", at(1, 1)) };
    let run_id = RecordRun::new(context.open_history().unwrap()).execute(&recorded).unwrap();
    let feedback = FeedbackService::new(Arc::new(
        SqliteFeedbackStore::open(context.paths.data_dir.join(HISTORY_DB_FILE)).unwrap(),
    ));
    let facts = FindingFacts {
        file: "src/<script>.rs".into(),
        category: "security".into(),
        source: "llm".into(),
        evidence: "query(&format!(\"{}\", input))".into(),
    };
    feedback.record(&repo_path, &facts, Verdict::Accepted, Scope::Repo).unwrap();
    let out = work.path().join("out");

    let code = import_run(&context, run_id, Some(&out), None).await.unwrap();

    assert_eq!(code, ExitCode::from(EXIT_EVAL_OK));
    let imported = FsCaseRepository::new(&out).load(&format!("run-{run_id}-qg-7")).unwrap();
    assert_eq!(imported.case.expected.len(), 1);
    assert_eq!(imported.case.language, "go");
    assert!(imported.patch.contains("func f()"));
    assert!(imported.base_dir.join("main.go").is_file());
}

#[tokio::test]
async fn import_run_without_out_stores_a_local_case_in_the_database() {
    let work = tempfile::tempdir().unwrap();
    let repo = work.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("main.go"), "package main\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(repo.join("main.go"), "package main\n\nfunc f() {}\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "change"]);
    let sha = git(&repo, &["rev-parse", "HEAD"]);
    let context = context(work.path(), true);
    let recorded = ReviewRun { repo_path: repo.display().to_string(), commit: Some(sha), ..live_run("shop", at(1, 1)) };
    let run_id = RecordRun::new(context.open_history().unwrap()).execute(&recorded).unwrap();
    let feedback = FeedbackService::new(Arc::new(
        SqliteFeedbackStore::open(context.paths.data_dir.join(HISTORY_DB_FILE)).unwrap(),
    ));
    let facts = FindingFacts {
        file: "src/<script>.rs".into(),
        category: "security".into(),
        source: "llm".into(),
        evidence: "query(&format!(\"{}\", input))".into(),
    };
    feedback.record(&repo.display().to_string(), &facts, Verdict::Accepted, Scope::Repo).unwrap();

    let code = import_run(&context, run_id, None, None).await.unwrap();

    assert_eq!(code, ExitCode::from(EXIT_EVAL_OK));
    let stored = LocalCaseStore::list(&*open_store(&context).unwrap(), &LocalCaseFilter::default()).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].origin, LocalCaseOrigin::Imported { run_id });
    assert_eq!(stored[0].status, LocalCaseStatus::Active);
    assert_eq!(stored[0].head_commit, git(&repo, &["rev-parse", "HEAD"]));
    assert!(!work.path().join("eval").exists(), "nothing is copied into a cases folder");
}

#[tokio::test]
async fn a_local_case_is_reviewed_from_its_commits_and_a_gone_one_is_skipped() {
    let work = tempfile::tempdir().unwrap();
    let repo = work.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("main.go"), "package main\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("main.go"), "package main\n\nfunc f() {}\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "change"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let context = context(work.path(), true);
    let store = open_store(&context).unwrap();
    let mounted = |id: &str, head: &str| {
        let input = LocalCaseInput {
            repo_path: repo.display().to_string(),
            base_commit: base.clone(),
            head_commit: head.into(),
            ..local_case_input(id)
        };
        LocalCase::new(input, at(1, 1)).unwrap()
    };
    assert_eq!(LocalCaseStore::insert_if_new(&*store, &mounted("mine", &head)).unwrap(), Insertion::Inserted);
    assert_eq!(LocalCaseStore::insert_if_new(&*store, &mounted("gone", &"0".repeat(40))).unwrap(), Insertion::Inserted);

    let only_local = EvalRunArgs { cases: None, only: vec!["mine".into(), "gone".into()], ..run_args(work.path()) };
    let code = run(context.clone(), only_local).await.unwrap();

    assert_eq!(code, ExitCode::from(EXIT_EVAL_OK));
    let stored = EvalStore::latest(&*store).unwrap().unwrap();
    assert_eq!(stored.results.len(), 1);
    assert_eq!(stored.results[0].case_id, "mine");
    assert_eq!(stored.results[0].source, CaseSource::Local);
    assert_eq!(stored.skipped.iter().map(|s| s.case_id.as_str()).collect::<Vec<_>>(), ["gone"]);
}

#[test]
fn eval_cases_list_archive_activate_and_delete_local_cases() {
    let work = tempfile::tempdir().unwrap();
    let context = context(work.path(), true);
    let all = |action| CasesArgs { repo: None, status: CaseStatusFilter::All, action };
    let store = open_store(&context).unwrap();
    LocalCaseStore::insert_if_new(&*store, &local_case_for_cli("kept")).unwrap();

    assert_eq!(cases(&context, all(None)).unwrap(), ExitCode::from(EXIT_EVAL_OK));
    assert_eq!(
        cases(&context, all(Some(CaseAction::Archive { id: "kept".into() }))).unwrap(),
        ExitCode::from(EXIT_EVAL_OK)
    );
    assert_eq!(LocalCaseStore::get(&*store, "kept").unwrap().unwrap().status, LocalCaseStatus::Archived);
    assert_eq!(
        cases(&context, all(Some(CaseAction::Activate { id: "kept".into() }))).unwrap(),
        ExitCode::from(EXIT_EVAL_OK)
    );
    assert_eq!(LocalCaseStore::get(&*store, "kept").unwrap().unwrap().status, LocalCaseStatus::Active);
    assert_eq!(
        cases(&context, all(Some(CaseAction::Delete { id: "kept".into() }))).unwrap(),
        ExitCode::from(EXIT_EVAL_OK)
    );
    assert!(LocalCaseStore::get(&*store, "kept").unwrap().is_none());
    assert!(cases(&context, all(Some(CaseAction::Delete { id: "kept".into() }))).is_err());
}

fn local_case_input(id: &str) -> LocalCaseInput {
    LocalCaseInput {
        repo_name: "shop".into(),
        repo_path: "/repos/shop".into(),
        base_commit: "1111111111111111111111111111111111111111".into(),
        head_commit: "2222222222222222222222222222222222222222".into(),
        origin: LocalCaseOrigin::Generated,
        case: parse_case(&format!(
            "id = \"{id}\"\nlanguage = \"go\"\n[[expected]]\nfile = \"main.go\"\nline = 3\ncategory = \"security\"\n"
        ))
        .unwrap(),
    }
}

fn local_case_for_cli(id: &str) -> LocalCase {
    LocalCase::new(local_case_input(id), at(1, 1)).unwrap()
}

#[tokio::test]
async fn importing_an_unknown_run_exits_with_the_error_code() {
    let work = tempfile::tempdir().unwrap();
    let args = EvalArgs {
        action: Some(EvalAction::ImportRun { run_id: 404, out: Some(work.path().join("out")), id: None }),
        run: run_args(work.path()),
    };

    assert_eq!(eval(context(work.path(), true), args).await, ExitCode::from(EXIT_EVAL_ERROR));
}

#[tokio::test]
async fn current_provenance_uses_the_model_chosen_in_the_settings() {
    let work = tempfile::tempdir().unwrap();
    let context = context(work.path(), true);
    context.server.write().unwrap().llm.model = "claude-sonnet-5-5".into();

    let provenance = ContextProvenance::new(context).current().await;

    assert_eq!(provenance.model, "claude-sonnet-5-5");
    assert_eq!(provenance.prompt_hash.len(), 64);
}

#[test]
fn progress_lines_do_not_panic() {
    let score = qgate_eval::domain::fixtures::score("a", 0, &[true], 0);

    StderrProgress.scored(&score, 1, 1);
}

#[tokio::test]
async fn with_tests_takes_the_test_agent_path_without_breaking_the_review() {
    let work = tempfile::tempdir().unwrap();
    let cases = work.path().join("cases");
    write_case(&cases);
    let loaded = FsCaseRepository::new(&cases).load("sqli").unwrap();
    let repo = GitWorkspace.materialize(&loaded).await.unwrap();
    let context = context(work.path(), true);
    context.server.write().unwrap().llm.claude_bin = "/definitely/missing/claude".into();
    let job = ReviewJob {
        repo: repo.root.clone(),
        base: repo.base.clone(),
        head: repo.head.clone(),
        requirements: loaded.case.requirements(),
        ticket: None,
        rule: None,
        with_tests: true,
    };

    let report = CliReviewRunner::new(context, Config::default()).run(&job).await.unwrap();

    assert_eq!(report.findings.len(), 1, "the normal review still runs");
    assert!(report.estimated_cost_usd.unwrap() >= CALL_COST_USD - 1e-9);
}

#[test]
fn flags_override_the_global_settings_which_override_the_defaults() {
    let work = tempfile::tempdir().unwrap();
    let context = context(work.path(), true);
    context.server.write().unwrap().llm.model = "claude-sonnet-5-5".into();
    context.server.write().unwrap().gate.fail_on = qgate_review::application::Severity::Minor;
    let args =
        |model: Option<&str>, effort| EvalRunArgs { model: model.map(String::from), effort, ..run_args(work.path()) };

    let from_settings = resolve_config(&context, &args(None, None)).unwrap();
    let overridden =
        resolve_config(&context, &args(Some("claude-opus-5-5"), Some(qgate_settings::application::Effort::Max)))
            .unwrap();

    assert_eq!(from_settings.llm.model, "claude-sonnet-5-5");
    assert_eq!(from_settings.gate.fail_on, qgate_review::application::Severity::Minor);
    assert_eq!(from_settings.gate, overridden.gate);
    assert_eq!(overridden.llm.model, "claude-opus-5-5");
    assert_eq!(overridden.llm.effort.as_str(), "max");
}

#[tokio::test]
async fn the_recorded_provenance_is_the_model_actually_used() {
    let work = tempfile::tempdir().unwrap();
    let cases = work.path().join("cases");
    write_case(&cases);
    let context = context(work.path(), true);
    let args = EvalRunArgs { model: Some("claude-sonnet-5-5".into()), ..run_args(&cases) };

    let code = run(context.clone(), args).await.unwrap();

    assert_eq!(code, ExitCode::from(EXIT_EVAL_OK));
    let stored = open_store(&context).unwrap().latest().unwrap().unwrap();
    assert_eq!(stored.provenance.model, "claude-sonnet-5-5");
}

#[tokio::test]
async fn resume_without_a_stopped_run_is_an_error_and_reviews_nothing() {
    let work = tempfile::tempdir().unwrap();
    let cases = work.path().join("cases");
    write_case(&cases);
    let context = context(work.path(), true);

    let error = run(context.clone(), EvalRunArgs { resume: true, ..run_args(&cases) }).await.unwrap_err();

    assert!(error.to_string().contains("no unfinished eval run"), "{error}");
    assert!(open_store(&context).unwrap().latest().unwrap().is_none());
}

#[test]
fn the_settings_hash_follows_the_review_settings_and_the_agents_only_when_they_run() {
    let work = tempfile::tempdir().unwrap();
    let context = context(work.path(), true);
    let config = resolve_config(&context, &run_args(work.path())).unwrap();
    let mut changed = config.clone();
    changed.llm.effort = qgate_settings::application::Effort::Max;
    let hash = |config: &Config, with_tests| settings_hash(&context, config, with_tests).unwrap();
    let (plain, with_tests) = (hash(&config, false), hash(&config, true));

    assert_ne!(plain, hash(&changed, false));
    context.server.write().unwrap().agents.model = "other".into();
    assert_eq!(plain, hash(&config, false));
    assert_ne!(with_tests, hash(&config, true));
}

#[test]
fn cases_default_to_the_working_tree_then_the_image_copy() {
    assert_eq!(default_cases_dir(true), Path::new("eval/cases"));
    assert_eq!(default_cases_dir(false), Path::new("/usr/share/qgate/eval/cases"));
    assert_eq!(resolve_cases_dir(Some("x".into())), Path::new("x"));
}

#[test]
fn model_and_effort_flags_are_validated() {
    use clap::Parser;
    let parse = |extra: &[&str]| {
        let mut argv = vec!["qgate", "eval"];
        argv.extend_from_slice(extra);
        crate::cli::args::Cli::try_parse_from(argv)
    };

    assert!(parse(&["--model", "claude-opus-5-5", "--effort", "xhigh"]).is_ok());
    let removed = parse(&["--config", "a.toml"]).unwrap();
    assert!(crate::cli::removed_notice(&removed.command).is_some(), "file configs are gone");
    assert!(parse(&["--model", "opus"]).is_err());
    assert!(parse(&["--model", "claude-opus-5-5[1m]"]).is_err());
    assert!(parse(&["--effort", "extreme"]).is_err());
}

struct FixedRepos(Vec<qgate_watch::domain::repo::WatchedRepo>);

impl qgate_watch::application::ports::RepoSource for FixedRepos {
    async fn list(
        &self,
    ) -> Result<Vec<qgate_watch::domain::repo::WatchedRepo>, qgate_watch::application::ports::WatchError> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn registered_repos_report_the_global_model() {
    use crate::cli::eval::runner::RegisteredRepoModels;
    use qgate_eval::application::RepoModels;
    use qgate_watch::domain::repo::WatchedRepo;
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = (dir.path().join("first"), dir.path().join("second"));
    let context = context(dir.path(), true);
    context.server.write().unwrap().llm.model = "claude-sonnet-5-5".into();
    let repos = FixedRepos([first, second].into_iter().map(WatchedRepo::from_path).collect());

    let models = RegisteredRepoModels::new(Arc::new(repos), context).list().await;

    let names: Vec<(&str, &str)> = models.iter().map(|m| (m.repo.as_str(), m.model.as_str())).collect();
    assert_eq!(names, [("first", "claude-sonnet-5-5"), ("second", "claude-sonnet-5-5")]);
}
