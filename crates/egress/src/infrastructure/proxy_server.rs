use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::ExchangeDir;
use crate::application::{
    AuthorizeTunnel, BlockReason, BlockedLog, HostResolver, INVALID_HOST, Refusal, normalize_host,
};

const MAX_CONNECTIONS: usize = 256;
const MAX_HEAD_BYTES: usize = 8 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(200);
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const HEAD_END: &[u8] = b"\r\n\r\n";
const ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";

pub struct ProxyServer {
    authorize: AuthorizeTunnel,
    exchange: ExchangeDir,
    blocked: Mutex<BlockedLog>,
    unsaved: AtomicBool,
}

struct Head {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    rest: Vec<u8>,
}

impl ProxyServer {
    pub fn new(exchange: ExchangeDir, resolver: Arc<dyn HostResolver>) -> Self {
        Self {
            authorize: AuthorizeTunnel::new(Arc::new(exchange.clone()), resolver)
                .with_grants(Arc::new(exchange.clone())),
            exchange,
            blocked: Mutex::default(),
            unsaved: AtomicBool::new(false),
        }
    }

    pub async fn serve(self: Arc<Self>, listener: TcpListener, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let mut connections = JoinSet::new();
        let mut flush = tokio::time::interval(FLUSH_INTERVAL);
        loop {
            let next = async {
                let slot = slots.clone().acquire_owned().await;
                (slot, listener.accept().await)
            };
            tokio::select! {
                () = &mut shutdown => break,
                _ = flush.tick() => {
                    self.save_blocked();
                    while connections.try_join_next().is_some() {}
                }
                (slot, accepted) = next => match accepted {
                    Ok((client, _)) => {
                        let server = self.clone();
                        connections.spawn(async move {
                            let _slot = slot;
                            let _ = server.handle(client).await;
                        });
                    }
                    Err(e) => {
                        eprintln!("qgate proxy: accept failed: {e}");
                        tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                    }
                },
            }
        }
        connections.shutdown().await;
        self.save_blocked();
    }

    async fn handle(&self, mut client: TcpStream) -> std::io::Result<()> {
        let head = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut client)).await {
            Ok(Ok(Some(head))) => head,
            Ok(Ok(None)) => return respond(&mut client, "400 Bad Request", "malformed proxy request").await,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Ok(()),
        };
        if head.method != "CONNECT" {
            let (host, port, origin_path) = plain_http_target(&head.target);
            let addresses = match self.authorize.authorize_plain_http(&host, port).await {
                Ok(addresses) => addresses,
                Err(Refusal::Blocked { host, port, reason }) => {
                    return self.refuse(&mut client, &host, port, reason).await;
                }
                Err(Refusal::Unresolvable { host }) => {
                    return respond(&mut client, "502 Bad Gateway", &format!("cannot resolve {host}")).await;
                }
            };
            return match connect(&addresses).await {
                Some(upstream) => forward_plain_http(client, upstream, &head, &origin_path).await,
                None => respond(&mut client, "502 Bad Gateway", &format!("cannot connect to {host}:{port}")).await,
            };
        }
        let addresses = match self.authorize.execute(&head.target).await {
            Ok(addresses) => addresses,
            Err(Refusal::Blocked { host, port, reason }) => return self.refuse(&mut client, &host, port, reason).await,
            Err(Refusal::Unresolvable { host }) => {
                return respond(&mut client, "502 Bad Gateway", &format!("cannot resolve {host}")).await;
            }
        };
        match connect(&addresses).await {
            Some(upstream) => tunnel(client, upstream, &head.rest).await,
            None => respond(&mut client, "502 Bad Gateway", &format!("cannot connect to {}", head.target)).await,
        }
    }

    async fn refuse(&self, client: &mut TcpStream, host: &str, port: u16, reason: BlockReason) -> std::io::Result<()> {
        let now = chrono::Utc::now().timestamp();
        self.blocked.lock().unwrap_or_else(PoisonError::into_inner).record(host, port, reason, now);
        self.unsaved.store(true, Ordering::Release);
        eprintln!("qgate proxy: {host}:{port} -> blocked ({})", reason.describe());
        let message = format!("blocked by qgate: {host}:{port}: {}", reason.describe());
        respond(client, "403 Forbidden", &message).await
    }

    fn save_blocked(&self) {
        if !self.unsaved.swap(false, Ordering::AcqRel) {
            return;
        }
        let log = self.blocked.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Err(e) = self.exchange.save_blocked(&log) {
            eprintln!("qgate proxy: cannot save the blocked hosts: {e}");
        }
    }
}

async fn read_head(client: &mut TcpStream) -> std::io::Result<Option<Head>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = client.read(&mut chunk).await?;
        if read == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.windows(HEAD_END.len()).position(|w| w == HEAD_END) {
            let rest = buffer[end + HEAD_END.len()..].to_vec();
            return Ok(parse_head(&buffer[..end], rest));
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Ok(None);
        }
    }
}

fn parse_head(head: &[u8], rest: Vec<u8>) -> Option<Head> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let first = lines.next()?;
    if first.contains('\r') || first.contains('\n') {
        return None;
    }
    let mut parts = first.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    let valid = !method.is_empty() && !target.is_empty() && version.starts_with("HTTP/1.") && parts.next().is_none();
    if !valid {
        return None;
    }
    let mut headers = Vec::new();
    for line in lines {
        if line.contains('\r') || line.contains('\n') {
            return None;
        }
        let (name, value) = line.split_once(':')?;
        let name = name.trim();
        if name.is_empty() || name.bytes().any(|b| b <= 0x20 || b >= 0x7f) {
            return None;
        }
        headers.push((name.to_string(), value.trim().to_string()));
    }
    Some(Head { method: method.to_string(), target: target.to_string(), headers, rest })
}

fn plain_http_target(target: &str) -> (String, u16, String) {
    let Ok(parsed) = url::Url::parse(target) else {
        return (INVALID_HOST.into(), 0, "/".into());
    };
    let raw_host = parsed.host_str().unwrap_or("");
    let host = crate::application::normalize_grant_host(raw_host)
        .or_else(|| normalize_host(raw_host))
        .unwrap_or_else(|| INVALID_HOST.into());
    let port = parsed.port_or_known_default().unwrap_or(0);
    let mut origin_path = parsed.path().to_string();
    if origin_path.is_empty() {
        origin_path.push('/');
    }
    if let Some(query) = parsed.query() {
        origin_path.push('?');
        origin_path.push_str(query);
    }
    (host, port, origin_path)
}

async fn forward_plain_http(
    mut client: TcpStream,
    mut upstream: TcpStream,
    head: &Head,
    origin_path: &str,
) -> std::io::Result<()> {
    let mut out = format!("{} {} HTTP/1.1\r\n", head.method, origin_path);
    for (name, value) in &head.headers {
        if name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    upstream.write_all(out.as_bytes()).await?;
    upstream.write_all(&head.rest).await?;
    let _ = tokio::time::timeout(TUNNEL_TIMEOUT, copy_bidirectional(&mut client, &mut upstream)).await;
    Ok(())
}

async fn connect(addresses: &[SocketAddr]) -> Option<TcpStream> {
    tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addresses)).await.ok()?.ok()
}

async fn tunnel(mut client: TcpStream, mut upstream: TcpStream, rest: &[u8]) -> std::io::Result<()> {
    client.write_all(ESTABLISHED).await?;
    upstream.write_all(rest).await?;
    let _ = tokio::time::timeout(TUNNEL_TIMEOUT, copy_bidirectional(&mut client, &mut upstream)).await;
    Ok(())
}

async fn respond(client: &mut TcpStream, status: &str, message: &str) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}\n",
        message.len() + 1
    );
    client.write_all(response.as_bytes()).await?;
    client.shutdown().await
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;
    use tokio::sync::oneshot;

    use super::*;
    use crate::application::{AllowlistSink, BlockedHostsSource};

    struct Dns(&'static str);
    impl HostResolver for Dns {
        fn resolve<'a>(&'a self, _host: &'a str, port: u16) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>> {
            Box::pin(async move { Ok(vec![SocketAddr::new(self.0.parse().unwrap(), port)]) })
        }
    }

    struct Running {
        address: SocketAddr,
        exchange: ExchangeDir,
        stop: oneshot::Sender<()>,
        task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    async fn start(allowed: &[&str], resolves_to: &'static str) -> Running {
        let dir = tempfile::tempdir().unwrap();
        let exchange = ExchangeDir::new(dir.path().to_path_buf());
        exchange.publish(&allowed.iter().map(|h| h.to_string()).collect::<Vec<_>>()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = Arc::new(ProxyServer::new(exchange.clone(), Arc::new(Dns(resolves_to))));
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(server.serve(listener, async {
            let _ = stopped.await;
        }));
        Running { address, exchange, stop, task, _dir: dir }
    }

    impl Running {
        async fn send(&self, request: &str) -> String {
            let mut stream = TcpStream::connect(self.address).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            response
        }

        async fn blocked_after_stop(self) -> Vec<(String, u16, BlockReason)> {
            let _ = self.stop.send(());
            self.task.await.unwrap();
            self.exchange.load().latest_first().into_iter().map(|b| (b.host, b.port, b.reason)).collect()
        }
    }

    #[tokio::test]
    async fn refused_requests_get_a_403_and_are_saved() {
        let proxy = start(&["github.com"], "140.82.121.4").await;
        assert!(proxy.send("CONNECT evil.com:443 HTTP/1.1\r\n\r\n").await.starts_with("HTTP/1.1 403"));
        let blocked = proxy.blocked_after_stop().await;
        assert_eq!(blocked, [("evil.com".to_string(), 443, BlockReason::NotAllowed)]);
    }

    #[tokio::test]
    async fn plain_http_is_refused_even_for_an_allowed_host() {
        let proxy = start(&["github.com"], "140.82.121.4").await;
        let response = proxy.send("GET http://github.com/x HTTP/1.1\r\nHost: github.com\r\n\r\n").await;
        assert!(response.contains("only HTTPS is allowed"), "{response}");
        assert_eq!(proxy.blocked_after_stop().await, [("github.com".to_string(), 80, BlockReason::PlainHttp)]);
    }

    #[tokio::test]
    async fn an_allowed_host_resolving_to_loopback_is_refused() {
        let proxy = start(&["github.com"], "127.0.0.1").await;
        let response = proxy.send("CONNECT github.com:443 HTTP/1.1\r\n\r\n").await;
        assert!(response.contains("internal address"), "{response}");
    }

    #[tokio::test]
    async fn a_published_change_applies_to_the_next_request() {
        let proxy = start(&["github.com"], "127.0.0.1").await;
        assert!(proxy.send("CONNECT crates.io:443 HTTP/1.1\r\n\r\n").await.contains("not on the allowlist"));
        proxy.exchange.publish(&["crates.io".into()]).unwrap();
        assert!(proxy.send("CONNECT crates.io:443 HTTP/1.1\r\n\r\n").await.contains("internal address"));
    }

    #[tokio::test]
    async fn malformed_requests_get_a_400() {
        let proxy = start(&[], "127.0.0.1").await;
        for request in [
            "nonsense\r\n\r\n",
            "CONNECT a.com:443 SMTP\r\n\r\n",
            "CONNECT a b HTTP/1.1\r\n\r\n",
            "GET http://a.com/ HTTP/1.1\r\nHost: a.com\nX-Injected: 1\r\n\r\n",
            "GET http://a.com/ HTTP/1.1\r\nBad\rHeader: 1\r\n\r\n",
        ] {
            assert!(proxy.send(request).await.starts_with("HTTP/1.1 400"), "{request:?}");
        }
    }

    #[tokio::test]
    async fn a_tunnel_confirms_then_forwards_both_ways_including_early_bytes() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(front.local_addr().unwrap()).await.unwrap();
        let (accepted, _) = front.accept().await.unwrap();
        let outgoing = connect(&[upstream.local_addr().unwrap()]).await.unwrap();
        let (mut server, _) = upstream.accept().await.unwrap();
        let running = tokio::spawn(async move { tunnel(accepted, outgoing, b"early").await });

        let mut confirmation = vec![0u8; ESTABLISHED.len()];
        client.read_exact(&mut confirmation).await.unwrap();
        assert_eq!(confirmation, ESTABLISHED);
        client.write_all(b" hello").await.unwrap();
        let mut received = [0u8; 11];
        server.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"early hello");
        server.write_all(b"bye").await.unwrap();
        drop(server);
        let mut answer = String::new();
        client.read_to_string(&mut answer).await.unwrap();
        assert_eq!(answer, "bye");
        drop(client);
        running.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn active_grant_allows_plain_http_and_internal_ports_until_cleared() {
        use crate::application::{GrantGuard, GrantRule, ProxyGrant};

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = upstream.local_addr().unwrap().port();
        let up_task = tokio::spawn(async move {
            let (mut conn, _) = upstream.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let n = conn.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("GET /hello?a=1 HTTP/1.1\r\n"), "{req}");
            assert!(!req.to_ascii_lowercase().contains("proxy-authorization"));
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await.unwrap();
        });

        let proxy = start(&[], "127.0.0.1").await;
        let req = format!(
            "GET http://host.docker.internal:{up_port}/hello?a=1 HTTP/1.1\r\nHost: host.docker.internal:{up_port}\r\nProxy-Authorization: secret\r\n\r\n"
        );
        assert!(proxy.send(&req).await.starts_with("HTTP/1.1 403"));

        let grant = ProxyGrant {
            run_id: "ev-1".into(),
            expires_at: chrono::Utc::now().timestamp() + 60,
            rules: vec![GrantRule {
                host: "host.docker.internal".into(),
                port: up_port,
                allow_plain_http: true,
                allow_internal: true,
            }],
        };
        let guard = GrantGuard::acquire(Arc::new(proxy.exchange.clone()), &grant).unwrap();
        let response = proxy.send(&req).await;
        assert!(response.starts_with("HTTP/1.1 200 OK") && response.ends_with("ok"), "{response}");
        up_task.await.unwrap();

        drop(guard);
        assert!(proxy.send(&req).await.starts_with("HTTP/1.1 403"));
    }

    #[tokio::test]
    async fn link_local_and_cloud_metadata_are_blocked_even_with_internal_grant() {
        use crate::application::{GrantRule, GrantSink, ProxyGrant};

        for metadata_ip in ["169.254.169.254", "fd00:ec2::254", "100.100.100.200"] {
            let proxy = start(&[], metadata_ip).await;
            let grant = ProxyGrant {
                run_id: "ev-2".into(),
                expires_at: chrono::Utc::now().timestamp() + 60,
                rules: vec![GrantRule {
                    host: "host.docker.internal".into(),
                    port: 80,
                    allow_plain_http: true,
                    allow_internal: true,
                }],
            };
            proxy.exchange.set_grant(&grant).unwrap();
            let resp = proxy.send("CONNECT host.docker.internal:80 HTTP/1.1\r\n\r\n").await;
            assert!(resp.starts_with("HTTP/1.1 403"), "{metadata_ip}: {resp}");
        }
    }
}
