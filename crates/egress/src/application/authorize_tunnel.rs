use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use super::{AllowlistSource, GrantSource, HostResolver};
use crate::domain::{
    BlockReason, GrantRule, INVALID_HOST, is_metadata_address, is_public, normalize_grant_host, normalize_host,
};

const HTTPS_PORT: u16 = 443;

struct NoGrant;
impl GrantSource for NoGrant {
    fn current_grant(&self) -> Option<crate::domain::ProxyGrant> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Blocked { host: String, port: u16, reason: BlockReason },
    Unresolvable { host: String },
}

pub struct AuthorizeTunnel {
    allowlist: Arc<dyn AllowlistSource>,
    grants: Arc<dyn GrantSource>,
    resolver: Arc<dyn HostResolver>,
}

impl AuthorizeTunnel {
    pub fn new(allowlist: Arc<dyn AllowlistSource>, resolver: Arc<dyn HostResolver>) -> Self {
        Self { allowlist, grants: Arc::new(NoGrant), resolver }
    }

    pub fn with_grants(mut self, grants: Arc<dyn GrantSource>) -> Self {
        self.grants = grants;
        self
    }

    pub async fn execute(&self, authority: &str) -> Result<Vec<SocketAddr>, Refusal> {
        let (name, port) = split_authority(authority);
        let now = chrono::Utc::now().timestamp();
        if let Some(rule) = self.grants.current_grant().and_then(|g| g.match_connect(name, port, now).cloned()) {
            return self.resolve_granted(name, port, &rule).await;
        }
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

    pub async fn authorize_plain_http(&self, raw_host: &str, port: u16) -> Result<Vec<SocketAddr>, Refusal> {
        let now = chrono::Utc::now().timestamp();
        let Some(rule) = self.grants.current_grant().and_then(|g| g.match_plain_http(raw_host, port, now).cloned())
        else {
            let host = normalize_grant_host(raw_host).unwrap_or_else(|| INVALID_HOST.into());
            return Err(Refusal::Blocked { host, port, reason: BlockReason::PlainHttp });
        };
        self.resolve_granted(raw_host, port, &rule).await
    }

    async fn resolve_granted(&self, raw_host: &str, port: u16, rule: &GrantRule) -> Result<Vec<SocketAddr>, Refusal> {
        let Some(host) = normalize_grant_host(raw_host) else {
            return Err(Refusal::Blocked { host: INVALID_HOST.into(), port, reason: BlockReason::InvalidHost });
        };
        let addresses = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![SocketAddr::new(ip, port)]
        } else {
            self.resolver.resolve(&host, port).await.unwrap_or_default()
        };
        if addresses.is_empty() {
            return Err(Refusal::Unresolvable { host });
        }
        if addresses.iter().any(|a| is_metadata_address(a.ip())) {
            return Err(Refusal::Blocked { host, port, reason: BlockReason::InternalAddress });
        }
        if !rule.allow_internal && addresses.iter().any(|a| !is_public(a.ip())) {
            return Err(Refusal::Blocked { host, port, reason: BlockReason::InternalAddress });
        }
        Ok(addresses)
    }
}

fn split_authority(authority: &str) -> (&str, u16) {
    if let Some(rest) = authority.strip_prefix('[')
        && let Some((host, after)) = rest.split_once("]:")
    {
        return (host, after.parse().unwrap_or(0));
    }
    let (name, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
    (name, port.parse().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;

    use super::*;
    use crate::domain::Allowlist;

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
