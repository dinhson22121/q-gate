use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use super::address::is_metadata_address;
use super::allowlist::normalize_host;

const MAX_GRANT_RULES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantRule {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub allow_plain_http: bool,
    #[serde(default)]
    pub allow_internal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyGrant {
    pub run_id: String,
    pub expires_at: i64,
    pub rules: Vec<GrantRule>,
}

impl ProxyGrant {
    pub fn validate(&self) -> Result<(), String> {
        if self.run_id.trim().is_empty() || self.run_id.len() > 128 {
            return Err("grant run_id must be 1..=128 characters".into());
        }
        if self.rules.len() > MAX_GRANT_RULES {
            return Err(format!("grant must list at most {MAX_GRANT_RULES} rules"));
        }
        for rule in &self.rules {
            if rule.port == 0 {
                return Err(format!("grant rule for '{}' must specify a non-zero port", rule.host));
            }
            if normalize_grant_host(&rule.host).is_none() {
                return Err(format!("grant rule host '{}' is invalid or forbidden", rule.host));
            }
        }
        Ok(())
    }

    pub fn is_active(&self, now: i64) -> bool {
        now <= self.expires_at
    }

    pub fn match_connect(&self, raw_host: &str, port: u16, now: i64) -> Option<&GrantRule> {
        if !self.is_active(now) || port == 0 {
            return None;
        }
        let target = normalize_grant_host(raw_host)?;
        self.rules.iter().find(|r| r.port == port && normalize_grant_host(&r.host).as_deref() == Some(target.as_str()))
    }

    pub fn match_plain_http(&self, raw_host: &str, port: u16, now: i64) -> Option<&GrantRule> {
        self.match_connect(raw_host, port, now).filter(|r| r.allow_plain_http)
    }
}

pub fn normalize_grant_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('*') {
        return None;
    }
    let unbracketed = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(trimmed);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_metadata_address(ip) {
            return None;
        }
        return Some(ip.to_string());
    }
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Some("localhost".into());
    }
    normalize_host(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(host: &str, port: u16, allow_plain_http: bool, allow_internal: bool) -> GrantRule {
        GrantRule { host: host.into(), port, allow_plain_http, allow_internal }
    }

    #[test]
    fn normalizes_hostnames_and_non_link_local_ips() {
        assert_eq!(normalize_grant_host("Host.Docker.Internal."), Some("host.docker.internal".into()));
        assert_eq!(normalize_grant_host("localhost"), Some("localhost".into()));
        assert_eq!(normalize_grant_host("192.168.1.5"), Some("192.168.1.5".into()));
        assert_eq!(normalize_grant_host("[::1]"), Some("::1".into()));
        assert_eq!(normalize_grant_host("169.254.169.254"), None);
        assert_eq!(normalize_grant_host("[fe80::1]"), None);
        assert_eq!(normalize_grant_host("[fd00:ec2::254]"), None);
        assert_eq!(normalize_grant_host("100.100.100.200"), None);
        assert_eq!(normalize_grant_host("*.example.com"), None);
        assert_eq!(normalize_grant_host(""), None);
    }

    #[test]
    fn matches_only_when_active_and_exact_host_port() {
        let grant = ProxyGrant {
            run_id: "run-1".into(),
            expires_at: 100,
            rules: vec![
                rule("host.docker.internal", 3000, true, true),
                rule("staging.example.com", 8443, false, false),
            ],
        };
        assert!(grant.validate().is_ok());
        assert!(grant.match_plain_http("host.docker.internal", 3000, 100).is_some());
        assert!(grant.match_plain_http("host.docker.internal", 3000, 101).is_none());
        assert!(grant.match_plain_http("host.docker.internal", 3001, 50).is_none());
        assert!(grant.match_connect("staging.example.com", 8443, 50).is_some());
        assert!(grant.match_plain_http("staging.example.com", 8443, 50).is_none());
    }
}
