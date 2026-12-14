mod authorize_tunnel;
mod blocked_hosts;
mod publish_allowlist;

use std::net::SocketAddr;

use futures::future::BoxFuture;

pub use crate::egress::domain::{
    Allowlist, BlockReason, BlockedHost, BlockedLog, DEFAULT_ALLOWED_HOSTS, INVALID_HOST, normalize_host,
};
pub use authorize_tunnel::{AuthorizeTunnel, Refusal};
pub use blocked_hosts::ListBlockedHosts;
pub use publish_allowlist::PublishAllowlist;

pub trait AllowlistSource: Send + Sync {
    fn current(&self) -> Allowlist;
}

pub trait AllowlistSink: Send + Sync {
    fn publish(&self, hosts: &[String]) -> std::io::Result<()>;
}

pub trait BlockedHostsSource: Send + Sync {
    fn load(&self) -> BlockedLog;
}

pub trait HostResolver: Send + Sync {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>>;
}

pub fn validate_allowed_hosts(hosts: &[String]) -> Result<(), String> {
    Allowlist::parse(hosts).map(|_| ())
}
