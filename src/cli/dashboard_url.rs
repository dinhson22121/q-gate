use std::net::{IpAddr, SocketAddr};

use anyhow::Result;

use super::pipeline::AppContext;

const ENV_DASHBOARD_PORT: &str = "QGATE_DASHBOARD_PORT";
const LOOPBACK_HOST: &str = "localhost";

pub fn dashboard_url(context: &AppContext) -> Result<String> {
    let bind = context.server().dashboard.bind_addr()?;
    Ok(format!("http://{}", public_authority(bind, (context.env)(ENV_DASHBOARD_PORT).as_deref())))
}

/// Compose sets the published port, and publishes it on loopback only.
pub fn exposure_warning(context: &AppContext, bind: SocketAddr) -> Option<String> {
    let published_by_compose = (context.env)(ENV_DASHBOARD_PORT).is_some();
    (!bind.ip().is_loopback() && !published_by_compose).then(|| open_to_network(bind))
}

fn open_to_network(bind: SocketAddr) -> String {
    format!(
        "warning: the dashboard has no login and listens on {bind}: anyone who can reach this address can read your \
         code and change the gate. Set dashboard.bind to 127.0.0.1 unless you trust the whole network"
    )
}

fn public_authority(bind: SocketAddr, published_port: Option<&str>) -> String {
    let port = published_port.and_then(|p| p.trim().parse::<u16>().ok()).filter(|p| *p != 0).unwrap_or(bind.port());
    let ip = bind.ip();
    let host = match ip {
        _ if ip.is_unspecified() || ip.is_loopback() => LOOPBACK_HOST.to_string(),
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    format!("{host}:{port}")
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, RwLock};

    use super::*;
    use qgate_settings::application::ServerConfig;
    use qgate_settings::infrastructure::{AppPaths, FileStore, SqliteServerConfigStore};

    fn context(dir: &Path, vars: &'static [(&'static str, &'static str)]) -> AppContext {
        AppContext::new(
            AppPaths::with_dirs(dir.join("config"), dir.join("data")),
            Arc::new(RwLock::new(ServerConfig::default())),
            Arc::new(FileStore::new(dir.join("config/credentials.toml"))),
            Arc::new(SqliteServerConfigStore::open(dir.join("data/qgate.db")).unwrap()),
            Arc::new(move |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())),
        )
    }

    #[test]
    fn the_url_needs_no_token_and_uses_the_published_port() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(dashboard_url(&context(dir.path(), &[])).unwrap(), "http://localhost:3690");
        let published = context(dir.path(), &[(ENV_DASHBOARD_PORT, "18080")]);
        assert_eq!(dashboard_url(&published).unwrap(), "http://localhost:18080");
    }

    #[test]
    fn only_a_bind_that_the_network_can_reach_is_warned_about() {
        let dir = tempfile::tempdir().unwrap();
        let native = context(dir.path(), &[]);
        assert_eq!(exposure_warning(&native, addr("127.0.0.1:3690")), None);
        assert!(exposure_warning(&native, addr("0.0.0.0:3690")).unwrap().contains("no login"));
        let compose = context(dir.path(), &[(ENV_DASHBOARD_PORT, "3690")]);
        assert_eq!(exposure_warning(&compose, addr("0.0.0.0:3690")), None);
    }

    fn addr(raw: &str) -> SocketAddr {
        raw.parse().unwrap()
    }

    #[test]
    fn wildcard_and_loopback_binds_use_localhost() {
        assert_eq!(public_authority(addr("0.0.0.0:8080"), None), "localhost:8080");
        assert_eq!(public_authority(addr("127.0.0.1:9000"), None), "localhost:9000");
        assert_eq!(public_authority(addr("[::]:8080"), None), "localhost:8080");
    }

    #[test]
    fn other_ips_are_used_as_is() {
        assert_eq!(public_authority(addr("192.168.1.5:8080"), None), "192.168.1.5:8080");
        assert_eq!(public_authority(addr("[fd00::1]:8080"), None), "[fd00::1]:8080");
    }

    #[test]
    fn published_port_wins_when_valid() {
        assert_eq!(public_authority(addr("0.0.0.0:8080"), Some(" 18080 ")), "localhost:18080");
        assert_eq!(public_authority(addr("0.0.0.0:8080"), Some("0")), "localhost:8080");
        assert_eq!(public_authority(addr("0.0.0.0:8080"), Some("http")), "localhost:8080");
    }
}
