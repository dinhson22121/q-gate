use futures::future::BoxFuture;

use crate::application::{ExecBackend, ExecRequest, ExecResult, FailureKind};

pub struct UnavailableBackend {
    reason: &'static str,
}

impl UnavailableBackend {
    pub fn new(reason: &'static str) -> Self {
        Self { reason }
    }
}

impl ExecBackend for UnavailableBackend {
    fn execute(&self, _request: ExecRequest) -> BoxFuture<'_, ExecResult> {
        Box::pin(async { ExecResult::failed(FailureKind::Unavailable, self.reason) })
    }
}
