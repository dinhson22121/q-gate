use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use futures::future::BoxFuture;

use super::EXIT_EVAL_OK;
use crate::cli::args::BuildArgs;
use crate::cli::pipeline::AppContext;
use crate::cli::serve::repo_source;
use qgate_eval::application::{
    BaseEnvironment, BaseModel, BaseRefreshConfig, BaseRefreshSettings, BaseRepo, BaseStore, BuildPlan, BuildProgress,
    BuildSummary, EvalBaseService, EvalError, RefreshEvalBases,
};
use qgate_eval::infrastructure::{ClaudeBaseModel, FsBaseStore, GitCodebase};
use qgate_watch::application::ports::RepoSource;

const BASES_DIR: &str = "eval-bases";
const REFRESH_POLL_INTERVAL: Duration = Duration::from_secs(600);

struct ServerBaseEnvironment {
    context: Arc<AppContext>,
}

fn base_store(context: &AppContext, repo_name: &str) -> FsBaseStore {
    FsBaseStore::new(&context.paths.data_dir.join(BASES_DIR), repo_name)
}

impl BaseEnvironment for ServerBaseEnvironment {
    fn repos(&self) -> BoxFuture<'_, Result<Vec<BaseRepo>, EvalError>> {
        Box::pin(async move {
            let repos = repo_source(&self.context).list().await.map_err(|e| EvalError::Storage(e.to_string()))?;
            Ok(repos.into_iter().map(|repo| BaseRepo { name: repo.name, path: repo.path }).collect())
        })
    }

    fn base_branch(&self) -> String {
        self.context.server().watch.base_branch
    }

    fn model(&self) -> Result<Arc<dyn BaseModel>, EvalError> {
        let llm = self.context.server().llm;
        let model = self
            .context
            .structured_model(&llm.model, llm.effort.as_str())
            .map_err(|e| EvalError::Runner(e.to_string()))?;
        Ok(Arc::new(ClaudeBaseModel::new(model)))
    }

    fn store(&self, repo_name: &str) -> Arc<dyn BaseStore> {
        Arc::new(base_store(&self.context, repo_name))
    }
}

pub fn eval_base_service(context: Arc<AppContext>) -> Arc<EvalBaseService> {
    Arc::new(EvalBaseService::new(
        Arc::new(GitCodebase),
        Arc::new(ServerBaseEnvironment { context }),
        Arc::new(chrono::Utc::now),
    ))
}

pub struct ServerBaseRefreshConfig {
    pub context: Arc<AppContext>,
}

impl BaseRefreshConfig for ServerBaseRefreshConfig {
    fn current(&self) -> BaseRefreshSettings {
        let eval = self.context.server().eval;
        BaseRefreshSettings {
            enabled: eval.base_auto_build,
            refresh_days: eval.base_refresh_days,
            max_sections: eval.base_max_parts,
        }
    }
}

pub fn base_refresher(service: Arc<EvalBaseService>, config: Arc<dyn BaseRefreshConfig>) -> RefreshEvalBases {
    RefreshEvalBases::new(service, config, Arc::new(chrono::Utc::now), REFRESH_POLL_INTERVAL)
}

pub fn built_cases_dir(context: &AppContext, repo_name: &str) -> Result<PathBuf> {
    let store = base_store(context, repo_name);
    if store.load()?.is_none() {
        bail!("'{repo_name}' has no eval base yet; run `qgate eval build --repo {repo_name}` first");
    }
    Ok(store.cases_dir())
}

struct StderrNotes;

impl BuildProgress for StderrNotes {
    fn note(&self, message: &str) {
        eprintln!("qgate eval: {message}");
    }
}

pub async fn build(context: Arc<AppContext>, args: BuildArgs) -> Result<ExitCode> {
    let service = eval_base_service(context.clone());
    let max_sections = args.max_sections.unwrap_or_else(|| context.server().eval.base_max_parts);
    if args.dry_run {
        print!("{}", render_plan(&args.repo, &service.plan(&args.repo, max_sections, args.rebuild).await?));
        return Ok(ExitCode::from(EXIT_EVAL_OK));
    }
    let summary = service.build(&args.repo, max_sections, args.rebuild, &StderrNotes).await?;
    print!("{}", render_summary(&args.repo, &summary));
    println!("Cases: {}", base_store(&context, &args.repo).cases_dir().display());
    Ok(ExitCode::from(EXIT_EVAL_OK))
}

fn render_plan(repo: &str, plan: &BuildPlan) -> String {
    let start = match (&plan.checkpoint, plan.checkpoint_lost) {
        (None, _) => "no checkpoint yet".to_string(),
        (Some(commit), true) => format!("checkpoint {commit} is gone, so it starts over"),
        (Some(commit), false) => format!("checkpoint {commit}"),
    };
    format!(
        "{repo} at {}: {} source file(s), {start}\n{} new file(s) to assign, {} part(s) to rebuild, {} unchanged\n",
        plan.commit,
        plan.source_files,
        plan.new_files.len(),
        plan.pending.len(),
        plan.unchanged
    )
}

fn render_summary(repo: &str, summary: &BuildSummary) -> String {
    let mut out = format!(
        "Eval base of {repo} at {}: {} built, {} unchanged, {} removed · ${:.2}\n",
        summary.commit,
        summary.built.len(),
        summary.unchanged,
        summary.removed.len(),
        summary.cost_usd
    );
    for (label, ids) in [
        ("Kept because edited by hand", &summary.kept_edited),
        ("No criteria that two readers agree on", &summary.without_criteria),
        ("Files that belong to no part", &summary.unassigned),
    ] {
        if !ids.is_empty() {
            out.push_str(&format!("{label}: {}\n", ids.join(", ")));
        }
    }
    if !summary.refuted.is_empty() {
        out.push_str("Dropped, because the last check did not accept the not_met label:\n");
        out.extend(summary.refuted.iter().map(|text| format!("- {text}\n")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_says_where_it_starts() {
        let plan = BuildPlan {
            commit: "new".into(),
            checkpoint: Some("old".into()),
            checkpoint_lost: false,
            source_files: 9,
            new_files: vec!["a.go".into()],
            pending: vec!["Login".into()],
            removed: 0,
            unchanged: 4,
        };

        let text = render_plan("shop", &plan);

        assert!(text.contains("checkpoint old") && text.contains("1 new file(s)") && text.contains("4 unchanged"));
        let lost = render_plan("shop", &BuildPlan { checkpoint_lost: true, ..plan.clone() });
        assert!(lost.contains("starts over"));
        assert!(render_plan("shop", &BuildPlan { checkpoint: None, ..plan }).contains("no checkpoint yet"));
    }

    #[test]
    fn the_summary_names_what_needs_attention() {
        let summary = BuildSummary {
            commit: "c".into(),
            built: vec!["shop-login".into()],
            kept_edited: vec!["shop-orders".into()],
            refuted: vec!["Codes expire".into()],
            cost_usd: 1.234,
            ..BuildSummary::default()
        };

        let text = render_summary("shop", &summary);

        assert!(text.contains("1 built") && text.contains("$1.23"));
        assert!(text.contains("edited by hand: shop-orders"));
        assert!(text.contains("not_met label:\n- Codes expire\n"));
        assert!(!text.contains("belong to no part"));
    }
}
