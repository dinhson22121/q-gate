use std::sync::Arc;

use anyhow::{Context, Result};
use futures::future::BoxFuture;
use serde_json::Value;

use super::agents::{apply_agent_policy, effort_name};
use super::pipeline::{AppContext, HISTORY_DB_FILE};
use super::serve::repo_source;
use qgate_conventions::application::RulebookService;
use qgate_history::application::RunRepository;
use qgate_policy::application::{
    GatePolicySource, PolicyDeps, PolicyError, PolicyModel, PolicyPrompt, PolicyService, RepoDirectory,
};
use qgate_policy::domain::ProposalDraft;
use qgate_policy::infrastructure::{
    ClaudePolicyModel, HistoryUseCases, RulebookUseCases, SettingsUseCases, SqliteProposalStore,
};
use qgate_review::application::GatePolicy;
use qgate_settings::application::{ServerConfig, SettingsDeps};
use qgate_watch::application::ports::RepoSource;

pub fn policy_service(
    context: Arc<AppContext>,
    settings: Arc<SettingsDeps>,
    rulebooks: Arc<RulebookService>,
    history: Arc<dyn RunRepository>,
) -> Result<Arc<PolicyService>> {
    let db = context.paths.data_dir.join(HISTORY_DB_FILE);
    let store = SqliteProposalStore::open(&db).with_context(|| format!("cannot open proposals in {}", db.display()))?;
    Ok(Arc::new(PolicyService::new(PolicyDeps {
        model: Arc::new(LivePolicyModel { context: context.clone() }),
        settings: Arc::new(SettingsUseCases::new(settings)),
        rulebooks: Arc::new(RulebookUseCases::new(rulebooks)),
        directory: Arc::new(ImportedRepos { context: context.clone() }),
        history: Arc::new(HistoryUseCases::new(history)),
        gates: Arc::new(GlobalGates),
        store: Arc::new(store),
        now: chrono::Utc::now,
    })))
}

struct LivePolicyModel {
    context: Arc<AppContext>,
}

impl LivePolicyModel {
    fn model(&self) -> Result<ClaudePolicyModel, PolicyError> {
        let server = self.context.server();
        let model = self
            .context
            .structured_model(&server.agents.model, effort_name(&server))
            .map_err(|e| PolicyError::ModelUnavailable(e.to_string()))?;
        Ok(ClaudePolicyModel::new(model))
    }
}

impl PolicyModel for LivePolicyModel {
    fn propose<'a>(&'a self, prompt: &'a PolicyPrompt) -> BoxFuture<'a, Result<ProposalDraft, PolicyError>> {
        Box::pin(async move { self.model()?.propose(prompt).await })
    }
}

struct ImportedRepos {
    context: Arc<AppContext>,
}

impl RepoDirectory for ImportedRepos {
    fn repos(&self) -> BoxFuture<'_, Result<Vec<String>, PolicyError>> {
        Box::pin(async move {
            let repos = repo_source(&self.context).list().await.map_err(|e| PolicyError::Storage(e.to_string()))?;
            Ok(repos.into_iter().map(|repo| repo.path.display().to_string()).collect())
        })
    }
}

struct GlobalGates;

impl GatePolicySource for GlobalGates {
    fn policy(&self, settings: &Value) -> GatePolicy {
        match serde_json::from_value::<ServerConfig>(settings.clone()) {
            Ok(server) => apply_agent_policy(server.review_config().gate_policy(), &server),
            Err(_) => GatePolicy::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use std::path::Path;

    use super::*;
    use qgate_history::infrastructure::SqliteRunRepository;
    use qgate_llm::{FakeModel, StructuredModel};
    use qgate_policy::domain::{ApprovalRequest, ProposalStatus};
    use qgate_review::application::Severity;
    use qgate_settings::application::EnvLookup;
    use qgate_settings::infrastructure::{AppPaths, FileStore, SqliteServerConfigStore};

    fn context(dir: &Path, model: Option<Arc<dyn StructuredModel>>, env: EnvLookup) -> Arc<AppContext> {
        let store = FileStore::new(dir.join("config/credentials.toml"));
        let server = ServerConfig::default();
        let mut context = AppContext::new(
            AppPaths::with_dirs(dir.join("config"), dir.join("data")),
            Arc::new(std::sync::RwLock::new(server)),
            Arc::new(store),
            Arc::new(SqliteServerConfigStore::open(dir.join("data/qgate.db")).unwrap()),
            env,
        );
        context.model_override = model;
        Arc::new(context)
    }

    fn service(context: Arc<AppContext>) -> Arc<PolicyService> {
        let db = context.paths.data_dir.join(HISTORY_DB_FILE);
        let history = Arc::new(SqliteRunRepository::open(&db).unwrap());
        let rulebooks = super::super::agents::rulebook_service(context.clone()).unwrap();
        policy_service(context.clone(), context.settings_deps(), rulebooks, history).unwrap()
    }

    #[tokio::test]
    async fn live_model_proposes_and_approval_writes_a_settings_version() {
        let answer = json!({
            "summary": "Block on failing generated tests",
            "settings_changes": [{"path": "agents.tests.on_fail", "value_json": "\"block\"", "reason": "asked"}],
            "rule_changes": [], "gate_changes": [], "check_suggestions": [], "unsupported": []
        });
        let dir = tempfile::tempdir().unwrap();
        let fake: Arc<dyn StructuredModel> = Arc::new(FakeModel::answering(answer));
        let context = context(dir.path(), Some(fake), Arc::new(|_: &str| None));
        let service = service(context.clone());
        let view = service.propose("Failing generated tests must block.", None).await.unwrap();
        assert_eq!(view.proposal.content.settings[0].path, "agents.tests.on_fail");
        let request = ApprovalRequest { settings: vec![0], ..ApprovalRequest::default() };
        let applied = service.approve(view.proposal.id, request).await.unwrap();
        assert_eq!(applied.proposal.status, ProposalStatus::Applied);
        assert_eq!(context.server().agents.tests.on_fail, qgate_settings::application::FailAction::Block);
        let rows = context.settings_store.recent(1).unwrap();
        assert_eq!(rows[0].changed_by, format!("policy-assistant:p{}", view.proposal.id));
    }

    #[tokio::test]
    async fn a_missing_claude_binary_is_reported_as_a_model_error() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(dir.path(), None, Arc::new(|_: &str| None));
        context.server.write().unwrap().llm.claude_bin = "/definitely/missing/claude".into();
        let service = service(context);
        let result = service.propose("x", None).await;
        assert!(matches!(result, Err(PolicyError::Model(ref m)) if m.contains("cannot start")), "{result:?}");
    }

    #[test]
    fn the_gate_policy_is_built_from_the_given_global_settings_and_agent_policies() {
        let mut settings = serde_json::to_value(ServerConfig::default()).unwrap();
        settings["gate"]["fail_on"] = json!("major");
        settings["agents"]["tests"]["on_fail"] = json!("block");
        let policy = GlobalGates.policy(&settings);
        assert_eq!(policy.fail_on, Severity::Major);
        assert!(policy.fail_on_test_failure);
        assert_eq!(GlobalGates.policy(&json!(1)), GatePolicy::default());
    }
}
