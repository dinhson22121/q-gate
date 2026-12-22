mod authorize_tunnel;
mod blocked_hosts;
mod publish_allowlist;

use std::net::SocketAddr;
use std::sync::Arc;

use futures::future::BoxFuture;

pub use crate::domain::{
    Allowlist, BlockReason, BlockedHost, BlockedLog, DEFAULT_ALLOWED_HOSTS, GrantRule, INVALID_HOST, ProxyGrant,
    normalize_grant_host, normalize_host,
};
pub use authorize_tunnel::{AuthorizeTunnel, AuthorizedConnection, Refusal};
pub use blocked_hosts::ListBlockedHosts;
pub use publish_allowlist::PublishAllowlist;

pub trait AllowlistSource: Send + Sync {
    fn current(&self) -> Allowlist;
}

pub trait AllowlistSink: Send + Sync {
    fn publish(&self, hosts: &[String]) -> std::io::Result<()>;
}

pub trait GrantSource: Send + Sync {
    fn current_grant(&self) -> Option<ProxyGrant>;
}

pub trait GrantSink: Send + Sync {
    fn set_grant(&self, grant: &ProxyGrant) -> std::io::Result<()>;
    fn clear_grant(&self) -> std::io::Result<()>;
}

pub struct GrantGuard {
    sink: Arc<dyn GrantSink>,
}

impl GrantGuard {
    pub fn acquire(sink: Arc<dyn GrantSink>, grant: &ProxyGrant) -> std::io::Result<Self> {
        grant.validate().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        sink.set_grant(grant)?;
        Ok(Self { sink })
    }
}

impl Drop for GrantGuard {
    fn drop(&mut self) {
        let _ = self.sink.clear_grant();
    }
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
