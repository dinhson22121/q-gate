use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::egress::application::{BlockedHost, ListBlockedHosts};

#[derive(Clone)]
pub struct EgressApiState {
    blocked: ListBlockedHosts,
}

impl EgressApiState {
    pub fn new(blocked: ListBlockedHosts) -> Self {
        Self { blocked }
    }
}

#[derive(Debug, Serialize)]
struct BlockedView {
    host: String,
    port: u16,
    reason: &'static str,
    count: u32,
    last_at: i64,
}

impl From<BlockedHost> for BlockedView {
    fn from(b: BlockedHost) -> Self {
        Self { host: b.host, port: b.port, reason: b.reason.describe(), count: b.count, last_at: b.last_at }
    }
}

#[derive(Debug, Serialize)]
struct BlockedResponse {
    enabled: bool,
    blocked: Vec<BlockedView>,
}

pub fn router(state: EgressApiState) -> Router {
    Router::new().route("/api/egress/blocked", get(blocked)).with_state(state)
}

async fn blocked(State(state): State<EgressApiState>) -> Json<BlockedResponse> {
    Json(BlockedResponse {
        enabled: state.blocked.is_enabled(),
        blocked: state.blocked.latest().into_iter().map(BlockedView::from).collect(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::egress::application::{BlockReason, BlockedHostsSource, BlockedLog};

    struct Log;
    impl BlockedHostsSource for Log {
        fn load(&self) -> BlockedLog {
            let mut log = BlockedLog::default();
            log.record("evil.com", 443, BlockReason::NotAllowed, 7);
            log
        }
    }

    async fn body(list: ListBlockedHosts) -> serde_json::Value {
        serde_json::to_value(blocked(State(EgressApiState::new(list))).await.0).unwrap()
    }

    #[tokio::test]
    async fn lists_blocked_hosts_with_a_readable_reason() {
        assert_eq!(
            body(ListBlockedHosts::new(Some(Arc::new(Log)))).await,
            serde_json::json!({"enabled": true, "blocked": [
                {"host": "evil.com", "port": 443, "reason": "not on the allowlist", "count": 1, "last_at": 7}
            ]})
        );
        assert_eq!(body(ListBlockedHosts::new(None)).await, serde_json::json!({"enabled": false, "blocked": []}));
    }
}
