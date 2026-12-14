use std::net::SocketAddr;
use std::sync::Arc;

use super::{AllowlistSource, HostResolver};
use crate::egress::domain::{BlockReason, INVALID_HOST, is_public, normalize_host};

const HTTPS_PORT: u16 = 443;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Blocked { host: String, port: u16, reason: BlockReason },
    Unresolvable { host: String },
}

pub struct AuthorizeTunnel {
    allowlist: Arc<dyn AllowlistSource>,
    resolver: Arc<dyn HostResolver>,
}

impl AuthorizeTunnel {
    pub fn new(allowlist: Arc<dyn AllowlistSource>, resolver: Arc<dyn HostResolver>) -> Self {
        Self { allowlist, resolver }
    }

    pub async fn execute(&self, authority: &str) -> Result<Vec<SocketAddr>, Refusal> {
        let (name, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
        let port: u16 = port.parse().unwrap_or(0);
        let Some(host) = normalize_host(name) else {
            return Err(Refusal::Blocked { host: INVALID_HOST.into(), port, reason: BlockReason::InvalidHost });
        };
        let blocked = |reason| Refusal::Blocked { host: host.clone(), port, reason };
        if !self.allowlist.current().allows(&host) {
            return Err(blocked(BlockReason::NotAllowed));
        }
        if port != HTTPS_PORT {
            return Err(blocked(BlockReason::Port));
        }
        let addresses = self.resolver.resolve(&host, port).await.unwrap_or_default();
        if addresses.is_empty() {
            return Err(Refusal::Unresolvable { host });
        }
        if addresses.iter().any(|address| !is_public(address.ip())) {
            return Err(blocked(BlockReason::InternalAddress));
        }
        Ok(addresses)
    }
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;

    use super::*;
    use crate::egress::domain::Allowlist;

    struct Hosts(&'static [&'static str]);
    impl AllowlistSource for Hosts {
        fn current(&self) -> Allowlist {
            Allowlist::parse(&self.0.iter().map(|h| h.to_string()).collect::<Vec<_>>()).unwrap()
        }
    }

    struct Dns(&'static [&'static str]);
    impl HostResolver for Dns {
        fn resolve<'a>(&'a self, _host: &'a str, port: u16) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>> {
            Box::pin(async move { Ok(self.0.iter().map(|ip| SocketAddr::new(ip.parse().unwrap(), port)).collect()) })
        }
    }

    async fn authorize(authority: &str, addresses: &'static [&'static str]) -> Result<Vec<SocketAddr>, Refusal> {
        AuthorizeTunnel::new(Arc::new(Hosts(&["github.com"])), Arc::new(Dns(addresses))).execute(authority).await
    }

    fn reason(result: Result<Vec<SocketAddr>, Refusal>) -> BlockReason {
        match result {
            Err(Refusal::Blocked { reason, .. }) => reason,
            other => panic!("expected a block, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_allowed_host_returns_the_checked_addresses() {
        let addresses = authorize("GitHub.com:443", &["140.82.121.4"]).await.unwrap();
        assert_eq!(addresses, ["140.82.121.4:443".parse().unwrap()]);
    }

    #[tokio::test]
    async fn hosts_outside_the_allowlist_other_ports_and_ip_literals_are_blocked() {
        let public = &["140.82.121.4"];
        assert_eq!(reason(authorize("evil.com:443", public).await), BlockReason::NotAllowed);
        assert_eq!(reason(authorize("host.docker.internal:3690", public).await), BlockReason::NotAllowed);
        assert_eq!(reason(authorize("github.com:22", public).await), BlockReason::Port);
        assert_eq!(reason(authorize("github.com", public).await), BlockReason::Port);
        for literal in ["169.254.169.254:443", "[::1]:443", "localhost:443", "bad host:443"] {
            assert_eq!(reason(authorize(literal, public).await), BlockReason::InvalidHost, "{literal}");
        }
    }

    #[tokio::test]
    async fn one_internal_address_blocks_the_host() {
        assert_eq!(
            reason(authorize("github.com:443", &["140.82.121.4", "192.168.1.1"]).await),
            BlockReason::InternalAddress
        );
    }

    #[tokio::test]
    async fn a_host_without_addresses_is_unresolvable_not_blocked() {
        assert_eq!(authorize("github.com:443", &[]).await, Err(Refusal::Unresolvable { host: "github.com".into() }));
    }
}
