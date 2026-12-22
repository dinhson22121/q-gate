mod flows;
mod guard;
mod handlers;
mod runs;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post, put};

use crate::application::{EvidenceComponentManager, FlowPlans, ManageEnvironments};
use qgate_web::{ApiToken, MutationGuard};

pub use guard::{REQUEST_HEADER, REQUEST_HEADER_VALUE};
pub use runs::{RunsApiState, runs_router};

pub const MAX_BODY_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub struct EvidenceApiState {
    service: Arc<ManageEnvironments>,
    component: Option<Arc<EvidenceComponentManager>>,
    flows: Option<Arc<FlowPlans>>,
    guard: Arc<MutationGuard>,
}

impl EvidenceApiState {
    pub fn new(service: Arc<ManageEnvironments>, allowed_hosts: Vec<String>, token: ApiToken) -> Self {
        let guard = Arc::new(MutationGuard::new(guard::REQUEST_HEADER_VALUE, &allowed_hosts, token));
        Self { service, component: None, flows: None, guard }
    }

    pub fn with_component(mut self, component: Arc<EvidenceComponentManager>) -> Self {
        self.component = Some(component);
        self
    }

    pub fn with_flows(mut self, flows: Arc<FlowPlans>) -> Self {
        self.flows = Some(flows);
        self
    }
}

pub fn router(state: EvidenceApiState) -> Router {
    Router::new()
        .route("/api/evidence/environments", get(handlers::list).post(handlers::create))
        .route("/api/evidence/environments/{id}", put(handlers::update).delete(handlers::delete))
        .route("/api/evidence/component", get(handlers::component_status))
        .route("/api/evidence/component/enable", post(handlers::component_enable))
        .route("/api/evidence/component/disable", post(handlers::component_disable))
        .route("/evidence/flows", get(flows::page))
        .route("/api/evidence/flows", get(flows::list))
        .route("/api/evidence/flows/generate", post(flows::generate))
        .route("/api/evidence/flows/{ticket}/{part}", put(flows::update))
        .route("/api/evidence/flows/{ticket}/{part}/approve", post(flows::approve))
        .route_layer(middleware::from_fn_with_state(state.clone(), guard::protect_mutations))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[cfg(test)]
mod flows_tests;
#[cfg(test)]
mod tests;
