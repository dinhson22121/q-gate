use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::args::ProxyArgs;
use super::pipeline::AppContext;
use super::serve::wait_for_termination;
use super::{EXIT_ERROR, EXIT_OK};
use crate::egress::application::PublishAllowlist;
use crate::egress::infrastructure::{ExchangeDir, ProxyServer, SystemResolver};

const PUBLISH_INTERVAL: Duration = Duration::from_secs(2);
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn proxy(args: &ProxyArgs) -> Result<ExitCode> {
    if args.check {
        return Ok(ExitCode::from(if is_listening(args.listen).await { EXIT_OK } else { EXIT_ERROR }));
    }
    let listener = TcpListener::bind(args.listen).await.with_context(|| format!("cannot listen on {}", args.listen))?;
    eprintln!("qgate proxy: listening on {} (allowlist in {})", args.listen, args.dir.display());
    let server = ProxyServer::new(ExchangeDir::new(args.dir.clone()), Arc::new(SystemResolver));
    Arc::new(server).serve(listener, wait_for_termination()).await;
    Ok(ExitCode::from(EXIT_OK))
}

async fn is_listening(listen: SocketAddr) -> bool {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    let address = SocketAddr::new(ip, listen.port());
    matches!(tokio::time::timeout(CHECK_TIMEOUT, TcpStream::connect(address)).await, Ok(Ok(_)))
}

pub struct AllowlistPublisher {
    context: Arc<AppContext>,
    publish: Option<PublishAllowlist>,
}

impl AllowlistPublisher {
    pub fn new(context: Arc<AppContext>) -> Self {
        let publish = context.egress_dir().map(|dir| PublishAllowlist::new(Arc::new(dir)));
        Self { context, publish }
    }

    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        let Some(publish) = &self.publish else { return };
        let mut failing = false;
        while !*stop.borrow() {
            let result = publish.execute(&self.context.server().runner.allowed_hosts);
            if let Err(e) = &result
                && !failing
            {
                eprintln!("qgate: warning: cannot publish the runner's allowed hosts: {e}");
            }
            failing = result.is_err();
            tokio::select! {
                () = tokio::time::sleep(PUBLISH_INTERVAL) => {}
                changed = stop.changed() => if changed.is_err() { return },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn check_reports_whether_the_proxy_listens() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap();
        let args = ProxyArgs { listen, dir: "/nonexistent".into(), check: true };
        assert_eq!(proxy(&args).await.unwrap(), ExitCode::from(EXIT_OK));
        drop(listener);
        assert_eq!(proxy(&args).await.unwrap(), ExitCode::from(EXIT_ERROR));
    }
}
