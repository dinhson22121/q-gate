use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use futures::future::BoxFuture;
use qgate_evidence::application::{EvidenceError, FlowGenerator, FlowPlans, FlowRequest};
use qgate_evidence::domain::flow::Flow;
use qgate_evidence::infrastructure::{ClaudeFlowGenerator, SqliteFlowPlanStore, TicketsAcSource};
use qgate_settings::application::CredentialStore;

use super::agents::effort_name;
use super::pipeline::AppContext;
use super::tickets::pick_testable;

pub fn flow_plans(context: Arc<AppContext>, store: Arc<dyn CredentialStore>, db: &Path) -> Result<Arc<FlowPlans>> {
    let tickets = {
        let context = context.clone();
        TicketsAcSource::new(move || pick_testable(&context.server().jira, &store))
    };
    let plans = FlowPlans::new(
        Arc::new(tickets),
        Arc::new(LiveFlowGenerator { context }),
        Arc::new(SqliteFlowPlanStore::open(db)?),
    );
    Ok(Arc::new(plans))
}

struct LiveFlowGenerator {
    context: Arc<AppContext>,
}

impl FlowGenerator for LiveFlowGenerator {
    fn generate<'a>(&'a self, request: &'a FlowRequest) -> BoxFuture<'a, Result<Flow, EvidenceError>> {
        Box::pin(async move {
            let server = self.context.server();
            let model = self
                .context
                .structured_model(&server.agents.model, effort_name(&server))
                .map_err(|err| EvidenceError::Generation(err.to_string()))?;
            ClaudeFlowGenerator::new(model).generate(request).await
        })
    }
}
