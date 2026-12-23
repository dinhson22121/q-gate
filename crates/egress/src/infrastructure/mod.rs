mod exchange_dir;
mod proxy_server;
mod request_body;

use std::net::SocketAddr;
use std::path::PathBuf;

use futures::future::BoxFuture;

pub use exchange_dir::ExchangeDir;
pub use proxy_server::ProxyServer;

use crate::application::HostResolver;

pub const ENV_EGRESS_DIR: &str = "QGATE_EGRESS_DIR";

pub fn exchange_dir(env: impl Fn(&str) -> Option<String>) -> Option<ExchangeDir> {
    env(ENV_EGRESS_DIR)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(|dir| ExchangeDir::new(PathBuf::from(dir)))
}

pub struct SystemResolver;

impl HostResolver for SystemResolver {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
    }
}
