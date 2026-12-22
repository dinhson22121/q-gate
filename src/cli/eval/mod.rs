pub(super) mod bases;
mod render;
pub(super) mod runner;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use super::agents::rulebook_service;
use super::args::{CaseAction, CasesArgs, DEFAULT_CASES_DIR, EvalAction, EvalArgs, EvalRunArgs, IMAGE_CASES_DIR};
use super::pipeline::{AppContext, HISTORY_DB_FILE};
use super::serve::repo_source;
use qgate_cache::application::digest;
use qgate_conventions::application::{RuleStatus, RulebookService};
use qgate_eval::application::{
    AddLocalCase, AddOutcome, CaseRepository, CompareToBaseline, EvalError, EvalExecutor, EvalOptions, EvalProgress,
    FileImportSink, ImportRun, ImportSink, ImportedCase, ListEvalRuns, LocalCaseFilter, LocalCaseSource,
    LocalImportSink, ManageLocalCases, NoEvalProgress, RunEval, StoredCase,
};
use qgate_eval::domain::scoring::CaseScore;
use qgate_eval::infrastructure::{
    CombinedCases, FsCaseRepository, FsRuleCaseStore, GitChangeExporter, GitCommitWorkspace, GitWorkspace,
    HistoryRunSource, SqliteEvalStore,
};
use qgate_feedback::application::{CriterionVerifications, FeedbackService};
use qgate_feedback::infrastructure::SqliteFeedbackStore;
use qgate_review::application::ReviewPreflight;
use qgate_review::infrastructure::claude_preflight::ClaudePreflight;
use qgate_settings::application::Config;
use qgate_watch::application::ports::RepoSource;
use render::{render_list, render_local_cases, render_run};
use runner::CliReviewRunner;

pub const EXIT_EVAL_OK: u8 = 0;
pub const EXIT_EVAL_ERROR: u8 = 1;
pub const EXIT_EVAL_REGRESSION: u8 = 2;
const LISTED_RUNS: u32 = 30;

pub async fn eval(context: Arc<AppContext>, args: EvalArgs) -> ExitCode {
    let result = match args.action {
        None => run(context, args.run).await,
        Some(EvalAction::ImportRun { run_id, out, id }) => import_run(&context, run_id, out.as_deref(), id).await,
        Some(EvalAction::List) => list(&context),
        Some(EvalAction::Cases(args)) => cases(&context, args),
        Some(EvalAction::Build(args)) => bases::build(context, args).await,
    };
    result.unwrap_or_else(|error| {
        eprintln!("qgate eval: error: {error:#}");
        ExitCode::from(EXIT_EVAL_ERROR)
    })
}

fn open_store(context: &AppContext) -> Result<Arc<SqliteEvalStore>> {
    let path = context.paths.data_dir.join(HISTORY_DB_FILE);
    let store = SqliteEvalStore::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
    Ok(Arc::new(store))
}

struct StderrProgress;

impl EvalProgress for StderrProgress {
    fn scored(&self, score: &CaseScore, done: usize, total: usize) {
        let counts = score.counts();
        eprintln!(
            "qgate eval: [{done}/{total}] {} run {}: TP {} FN {} FP {} unlabeled {} · ${:.2} · {:.1}s",
            score.case_id,
            score.repetition + 1,
            counts.tp,
            counts.missed,
            counts.fp,
            counts.unlabeled,
            score.cost_usd,
            score.duration_ms as f64 / 1000.0
        );
        if let Some(tests) = &score.tests {
            eprintln!("qgate eval: [{done}/{total}] {} tests {}", score.case_id, tests.summary());
        }
    }
}

fn default_cases_dir(local_exists: bool) -> PathBuf {
    PathBuf::from(if local_exists { DEFAULT_CASES_DIR } else { IMAGE_CASES_DIR })
}

fn is_custom_cases(explicit: Option<&Path>) -> bool {
    explicit.is_some_and(|dir| dir != Path::new(DEFAULT_CASES_DIR) && dir != Path::new(IMAGE_CASES_DIR))
}

fn resolve_cases_dir(explicit: Option<PathBuf>) -> PathBuf {
    explicit.unwrap_or_else(|| default_cases_dir(Path::new(DEFAULT_CASES_DIR).is_dir()))
}

fn resolve_config(context: &AppContext, args: &EvalRunArgs) -> Result<Config> {
    let mut config = context.effective()?.review;
    if let Some(model) = &args.model {
        config.llm.model.clone_from(model);
    }
    if let Some(effort) = args.effort {
        config.llm.effort = effort;
    }
    Ok(config)
}

fn settings_hash(context: &AppContext, config: &Config, with_tests: bool) -> Result<String> {
    let agents = with_tests.then(|| context.server().agents);
    Ok(digest([serde_json::to_vec(config)?, serde_json::to_vec(&agents)?]))
}

pub struct ServerEvalExecutor {
    context: Arc<AppContext>,
}

impl ServerEvalExecutor {
    pub fn new(context: Arc<AppContext>) -> Self {
        Self { context }
    }
}

impl EvalExecutor for ServerEvalExecutor {
    fn run(&self, repo: Option<String>) -> futures::future::BoxFuture<'_, Result<(), EvalError>> {
        let context = self.context.clone();
        Box::pin(async move { run_background(context, repo).await.map_err(|e| EvalError::Runner(format!("{e:#}"))) })
    }
}

async fn background_cases(context: &Arc<AppContext>, repo: Option<&str>) -> Result<CombinedCases> {
    let registered = repo_source(context).list().await?;
    let wanted: Vec<_> =
        registered.into_iter().filter(|r| repo.is_none_or(|path| r.path.as_path() == Path::new(path))).collect();
    if let Some(path) = repo.filter(|_| wanted.is_empty()) {
        bail!("no repository {path}");
    }
    let rulebooks = rulebook_service(context.clone())?;
    let mut cases = CombinedCases::default();
    if repo.is_none() {
        cases = cases.with(FsCaseRepository::new(resolve_cases_dir(None)));
    }
    for repo in wanted {
        let store = FsRuleCaseStore::new(&context.paths.data_dir.join(bases::BASES_DIR), &repo.name);
        let learned = FsCaseRepository::new(store.cases_dir());
        cases = cases.leaving_out(cases_without_rule(&learned, &rulebooks).await?).with(learned);
    }
    Ok(cases)
}

async fn cases_without_rule(cases: &FsCaseRepository, rulebooks: &RulebookService) -> Result<Vec<String>> {
    let mut without = Vec::new();
    for id in cases.ids()? {
        let Some(rule) = cases.load(&id)?.case.rule else { continue };
        let found = rulebooks.find_rule(rule.repo.as_deref(), &rule.title).await?;
        if found.is_none_or(|rule| rule.status == RuleStatus::Rejected) {
            without.push(id);
        }
    }
    Ok(without)
}

async fn run_background(context: Arc<AppContext>, repo: Option<String>) -> Result<()> {
    let cases = background_cases(&context, repo.as_deref()).await?;
    let config = context.effective()?.review;
    let store = open_store(&context)?;
    ReviewPreflight::new(Arc::new(ClaudePreflight::new(
        context.structured_model(&config.llm.model, config.llm.effort.as_str())?,
        &config.llm.model,
    )))
    .ensure_available()
    .await?;
    let local = LocalCaseSource { store: store.clone(), workspace: Arc::new(GitCommitWorkspace) };
    let use_case = RunEval::new(
        Arc::new(cases),
        Arc::new(GitWorkspace),
        Arc::new(CliReviewRunner::new(context.clone(), config.clone())),
        store.clone(),
        store,
        Arc::new(chrono::Utc::now),
        local,
    );
    let options = EvalOptions {
        only: Vec::new(),
        runs: 1,
        with_tests: false,
        custom_cases: repo.is_some(),
        repo_path: repo,
        settings_hash: settings_hash(&context, &config, false)?,
        resume: false,
    };
    let provenance = context.provenance(&config.llm.model).await;
    use_case.execute(&options, provenance, &NoEvalProgress).await?;
    Ok(())
}

async fn run(context: Arc<AppContext>, args: EvalRunArgs) -> Result<ExitCode> {
    let config = resolve_config(&context, &args)?;
    let store = open_store(&context)?;
    let comparer = CompareToBaseline::new(store.clone());
    let baseline = args.baseline.map(|reference| comparer.resolve(reference)).transpose()?;
    ReviewPreflight::new(Arc::new(ClaudePreflight::new(
        context.structured_model(&config.llm.model, config.llm.effort.as_str())?,
        &config.llm.model,
    )))
    .ensure_available()
    .await?;
    let custom_cases = args.repo.is_some() || is_custom_cases(args.cases.as_deref());
    let cases_dir = match &args.repo {
        Some(repo) => bases::built_cases_dir(&context, repo)?,
        None => resolve_cases_dir(args.cases.clone()),
    };
    let local = LocalCaseSource { store: store.clone(), workspace: Arc::new(GitCommitWorkspace) };
    let use_case = RunEval::new(
        Arc::new(FsCaseRepository::new(cases_dir)),
        Arc::new(GitWorkspace),
        Arc::new(CliReviewRunner::new(context.clone(), config.clone())),
        store.clone(),
        store,
        Arc::new(chrono::Utc::now),
        local,
    );
    let options = EvalOptions {
        only: args.only,
        runs: args.runs,
        with_tests: args.with_tests,
        custom_cases,
        repo_path: None,
        settings_hash: settings_hash(&context, &config, args.with_tests)?,
        resume: args.resume,
    };
    let provenance = context.provenance(&config.llm.model).await;
    let stored = use_case.resumable(&options, &provenance)?;
    if stored > 0 {
        eprintln!("qgate eval: a stopped run with this setup has {stored} stored result(s); {}", resume_note(&options));
    }
    let run = match use_case.execute(&options, provenance.clone(), &StderrProgress).await {
        Ok(run) => run,
        Err(error) => {
            if use_case.resumable(&options, &provenance)? > 0 {
                eprintln!("qgate eval: finished results are kept; run the same command with --resume to continue");
            }
            return Err(error.into());
        }
    };
    let comparison = baseline.map(|baseline| comparer.execute(&run, &baseline, args.max_drop)).transpose()?;
    if args.json {
        let body = serde_json::json!({ "run": run, "comparison": comparison });
        println!("{}", serde_json::to_string_pretty(&body)?);
    } else {
        print!("{}", render_run(&run, comparison.as_ref()));
    }
    let regressed = comparison.is_some_and(|c| c.regressed);
    Ok(ExitCode::from(if regressed { EXIT_EVAL_REGRESSION } else { EXIT_EVAL_OK }))
}

fn resume_note(options: &EvalOptions) -> &'static str {
    if options.resume { "cases that did not change are not reviewed again" } else { "use --resume to continue it" }
}

async fn import_run(context: &AppContext, run_id: i64, out: Option<&Path>, id: Option<String>) -> Result<ExitCode> {
    let db = context.paths.data_dir.join(HISTORY_DB_FILE);
    let feedback_store = Arc::new(SqliteFeedbackStore::open(&db)?);
    let source = HistoryRunSource::new(
        context.open_history()?,
        Arc::new(FeedbackService::new(feedback_store.clone())),
        Arc::new(CriterionVerifications::new(feedback_store)),
    );
    let server = context.server();
    let local_case_cap = server.eval.local_case_cap;
    let sink: Arc<dyn ImportSink> = match out {
        Some(dir) => Arc::new(FileImportSink::new(Arc::new(FsCaseRepository::new(dir)))),
        None => {
            let add = AddLocalCase::new(open_store(context)?, Arc::new(chrono::Utc::now));
            Arc::new(LocalImportSink::new(add, local_case_cap))
        }
    };
    let use_case = ImportRun::new(Arc::new(source), Arc::new(GitChangeExporter), sink);
    let imported = use_case.execute(run_id, id, &server.watch.base_branch).await?;
    report_import(run_id, &imported, out, local_case_cap);
    Ok(ExitCode::from(EXIT_EVAL_OK))
}

fn report_import(run_id: i64, imported: &ImportedCase, out: Option<&Path>, local_case_cap: usize) {
    let summary = format!(
        "{} expected, {} forbidden, {} labelled criteria",
        imported.expected, imported.forbidden, imported.labelled_criteria
    );
    match &imported.stored {
        StoredCase::File { id } => {
            let location = out.map_or_else(|| id.clone(), |dir| format!("{}/{id}", dir.display()));
            println!("Created {location} from run {run_id}: {summary}");
        }
        StoredCase::Local(AddOutcome::Added { id, archived }) => {
            println!("Stored local case {id} from run {run_id}: {summary}");
            if !archived.is_empty() {
                println!(
                    "Archived {} older local case(s) to keep at most {local_case_cap} per repo: {}",
                    archived.len(),
                    archived.join(", ")
                );
            }
        }
        StoredCase::Local(AddOutcome::Duplicate { existing_id }) => {
            println!("Run {run_id} is already stored as local case {existing_id}; nothing was added.");
        }
    }
    if imported.unlabelled_criteria > 0 {
        println!("{} criteria have no `expect` yet and are not scored.", imported.unlabelled_criteria);
    }
    println!("Review the case before relying on it: findings you never judged are not labelled.");
}

fn list(context: &AppContext) -> Result<ExitCode> {
    let runs = ListEvalRuns::new(open_store(context)?).execute(LISTED_RUNS)?;
    let runs: Vec<_> = runs.into_iter().map(|entry| entry.run).collect();
    print!("{}", render_list(&runs));
    Ok(ExitCode::from(EXIT_EVAL_OK))
}

fn cases(context: &AppContext, args: CasesArgs) -> Result<ExitCode> {
    let manage = ManageLocalCases::new(open_store(context)?);
    match args.action {
        None => {
            let filter = LocalCaseFilter { repo_name: args.repo, status: args.status.status() };
            print!("{}", render_local_cases(&manage.list(&filter)?));
        }
        Some(CaseAction::Archive { id }) => {
            manage.archive(&id)?;
            println!("Archived local case {id}.");
        }
        Some(CaseAction::Activate { id }) => {
            manage.activate(&id)?;
            println!("Activated local case {id}.");
        }
        Some(CaseAction::Delete { id }) => {
            manage.delete(&id)?;
            println!("Deleted local case {id}.");
        }
    }
    Ok(ExitCode::from(EXIT_EVAL_OK))
}
