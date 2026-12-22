use std::sync::Arc;

use futures::future::BoxFuture;
use qgate_conventions::application::{Rule, RuleStatus, RulebookService, TeamRule};
use qgate_settings::application::SettingsError;
use qgate_settings::application::transfer::GlobalRulesPort;
use qgate_settings::domain::transfer::{GlobalRuleStatus, GlobalRuleTransfer};

pub struct RulebookGlobalRules {
    service: Arc<RulebookService>,
}

impl RulebookGlobalRules {
    pub fn new(service: Arc<RulebookService>) -> Self {
        Self { service }
    }
}

fn to_transfer_status(status: RuleStatus) -> GlobalRuleStatus {
    match status {
        RuleStatus::Proposed => GlobalRuleStatus::Proposed,
        RuleStatus::Approved => GlobalRuleStatus::Approved,
        RuleStatus::Rejected => GlobalRuleStatus::Rejected,
    }
}

fn from_transfer_status(status: GlobalRuleStatus) -> RuleStatus {
    match status {
        GlobalRuleStatus::Proposed => RuleStatus::Proposed,
        GlobalRuleStatus::Approved => RuleStatus::Approved,
        GlobalRuleStatus::Rejected => RuleStatus::Rejected,
    }
}

fn to_transfer(rule: Rule) -> GlobalRuleTransfer {
    GlobalRuleTransfer {
        title: rule.title,
        description: rule.description,
        scope_globs: rule.scope_globs,
        status: to_transfer_status(rule.status),
    }
}

fn to_team_rule(rule: GlobalRuleTransfer) -> TeamRule {
    TeamRule {
        replaces: None,
        title: rule.title,
        description: rule.description,
        scope_globs: rule.scope_globs,
        status: from_transfer_status(rule.status),
    }
}

impl GlobalRulesPort for RulebookGlobalRules {
    fn list_global_rules(&self) -> BoxFuture<'_, Result<Vec<GlobalRuleTransfer>, SettingsError>> {
        Box::pin(async move {
            let global = self.service.global_rules().await.map_err(|e| SettingsError::Storage(e.to_string()))?;
            Ok(global.rules.into_iter().map(to_transfer).collect())
        })
    }

    fn replace_global_rules(&self, rules: Vec<GlobalRuleTransfer>) -> BoxFuture<'_, Result<(), SettingsError>> {
        Box::pin(async move {
            let writes: Vec<TeamRule> = rules.into_iter().map(to_team_rule).collect();
            self.service.replace_global_rules(writes).await.map_err(|e| SettingsError::Storage(e.to_string()))?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qgate_conventions::application::fakes::{FakeModel, MemoryRepo, MemoryStore};

    fn service() -> Arc<RulebookService> {
        Arc::new(RulebookService::new(
            Arc::new(FakeModel::default()),
            Arc::new(MemoryRepo::default()),
            Arc::new(MemoryStore::default()),
        ))
    }

    #[tokio::test]
    async fn lists_and_replaces_global_rules_without_ids() {
        let svc = service();
        let adapter = RulebookGlobalRules::new(svc.clone());
        assert!(adapter.list_global_rules().await.unwrap().is_empty());

        let incoming = vec![
            GlobalRuleTransfer {
                title: "Keep domain pure".into(),
                description: "Domain must not depend on IO.".into(),
                scope_globs: vec!["**/domain/**".into()],
                status: GlobalRuleStatus::Approved,
            },
            GlobalRuleTransfer {
                title: "Avoid unwrap".into(),
                description: "Propagate errors.".into(),
                scope_globs: vec![],
                status: GlobalRuleStatus::Proposed,
            },
        ];
        adapter.replace_global_rules(incoming.clone()).await.unwrap();
        assert_eq!(adapter.list_global_rules().await.unwrap(), incoming);

        let stored = svc.global_rules().await.unwrap();
        assert_eq!(stored.rules[0].id, "G1");
        assert_eq!(stored.rules[1].id, "G2");
    }
}
