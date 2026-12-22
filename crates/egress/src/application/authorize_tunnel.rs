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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedConnection {
    pub addresses: Vec<SocketAddr>,
    pub grant_run_id: Option<String>,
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
        self.authorize_connect(authority).await.map(|c| c.addresses)
    }

    pub async fn authorize_connect(&self, authority: &str) -> Result<AuthorizedConnection, Refusal> {
        let (name, port) = split_authority(authority);
        let refusal = match self.authorize_allowlisted(name, port).await {
            Ok(addresses) => return Ok(AuthorizedConnection { addresses, grant_run_id: None }),
            Err(refusal) => refusal,
        };
        let now = chrono::Utc::now().timestamp();
        if let Some(grant) = self.grants.current_grant()
            && let Some(rule) = grant.match_connect(name, port, now).cloned()
        {
            let addresses = self.resolve_granted(name, port, &rule).await?;
            return Ok(AuthorizedConnection { addresses, grant_run_id: Some(grant.run_id) });
        }
        Err(refusal)
    }

    async fn authorize_allowlisted(&self, name: &str, port: u16) -> Result<Vec<SocketAddr>, Refusal> {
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

    pub async fn authorize_plain_http(&self, raw_host: &str, port: u16) -> Result<AuthorizedConnection, Refusal> {
        let now = chrono::Utc::now().timestamp();
        let Some(grant) = self.grants.current_grant() else {
            let host = normalize_grant_host(raw_host).unwrap_or_else(|| INVALID_HOST.into());
            return Err(Refusal::Blocked { host, port, reason: BlockReason::PlainHttp });
        };
        let Some(rule) = grant.match_plain_http(raw_host, port, now).cloned() else {
            let host = normalize_grant_host(raw_host).unwrap_or_else(|| INVALID_HOST.into());
            return Err(Refusal::Blocked { host, port, reason: BlockReason::PlainHttp });
        };
        let addresses = self.resolve_granted(raw_host, port, &rule).await?;
        Ok(AuthorizedConnection { addresses, grant_run_id: Some(grant.run_id) })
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

    #[tokio::test]
    async fn authorize_connect_marks_only_grant_only_connections_with_run_id() {
        use crate::domain::{GrantRule, ProxyGrant};

        struct FixedGrant(ProxyGrant);
        impl GrantSource for FixedGrant {
            fn current_grant(&self) -> Option<ProxyGrant> {
                Some(self.0.clone())
            }
        }

        let grant = ProxyGrant {
            run_id: "run-99".into(),
            expires_at: chrono::Utc::now().timestamp() + 60,
            rules: vec![
                GrantRule { host: "github.com".into(), port: 443, allow_plain_http: false, allow_internal: false },
                GrantRule {
                    host: "staging.example.com".into(),
                    port: 8443,
                    allow_plain_http: true,
                    allow_internal: false,
                },
            ],
        };
        let auth = AuthorizeTunnel::new(Arc::new(Hosts(&["github.com"])), Arc::new(Dns(&["140.82.121.4"])))
            .with_grants(Arc::new(FixedGrant(grant)));

        let allowlisted = auth.authorize_connect("github.com:443").await.unwrap();
        assert_eq!(allowlisted.grant_run_id, None);

        let granted = auth.authorize_connect("staging.example.com:8443").await.unwrap();
        assert_eq!(granted.grant_run_id.as_deref(), Some("run-99"));

        let plain = auth.authorize_plain_http("staging.example.com", 8443).await.unwrap();
        assert_eq!(plain.grant_run_id.as_deref(), Some("run-99"));
    }
}
