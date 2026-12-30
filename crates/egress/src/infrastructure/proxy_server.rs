use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::ExchangeDir;
use super::request_body::BodyFraming;
use crate::application::{
    AuthorizeTunnel, BlockReason, BlockedLog, GrantSource, HostResolver, INVALID_HOST, Refusal, normalize_host,
};

const MAX_CONNECTIONS: usize = 256;
const MAX_HEAD_BYTES: usize = 8 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const GRANT_WATCH_INTERVAL: Duration = Duration::from_millis(250);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(200);
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const HEAD_END: &[u8] = b"\r\n\r\n";
const OWN_ANSWER_HEADER: &str = "X-Qgate-Proxy-Error";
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
            if head.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("upgrade")) {
                return respond(&mut client, "400 Bad Request", "upgrade is not supported").await;
            }
            let Some(framing) = BodyFraming::of(&head.headers) else {
                return respond(&mut client, "400 Bad Request", "ambiguous request body length").await;
            };
            let (host, port, origin_path) = plain_http_target(&head.target);
            let authorized = match self.authorize.authorize_plain_http(&host, port).await {
                Ok(authorized) => authorized,
                Err(Refusal::Blocked { host, port, reason }) => {
                    return self.refuse(&mut client, &host, port, reason).await;
                }
                Err(Refusal::Unresolvable { host }) => {
                    return respond(&mut client, "502 Bad Gateway", &format!("cannot resolve {host}")).await;
                }
            };
            let grant = authorized.grant_run_id.as_deref().map(|id| (&self.exchange, id));
            return match connect(&authorized.addresses).await {
                Some(upstream) => {
                    let request = build_plain_http_request(&head, &host, port, &origin_path);
                    until_revoked(exchange_once(client, upstream, &request, &head.rest, framing), grant).await;
                    Ok(())
                }
                None => respond(&mut client, "502 Bad Gateway", &format!("cannot connect to {host}:{port}")).await,
            };
        }
        let authorized = match self.authorize.authorize_connect(&head.target).await {
            Ok(authorized) => authorized,
            Err(Refusal::Blocked { host, port, reason }) => return self.refuse(&mut client, &host, port, reason).await,
            Err(Refusal::Unresolvable { host }) => {
                return respond(&mut client, "502 Bad Gateway", &format!("cannot resolve {host}")).await;
            }
        };
        let grant = authorized.grant_run_id.as_deref().map(|id| (&self.exchange, id));
        match connect(&authorized.addresses).await {
            Some(upstream) => tunnel(client, upstream, &head.rest, grant).await,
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
    if parsed.scheme() != "http" {
        return (INVALID_HOST.into(), 0, "/".into());
    }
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

fn format_host_header(host: &str, port: u16) -> String {
    let formatted = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
    if port == 80 { formatted } else { format!("{formatted}:{port}") }
}

fn connection_hop_headers(headers: &[(String, String)]) -> Vec<String> {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, value)| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect()
}

fn build_plain_http_request(head: &Head, host: &str, port: u16, origin_path: &str) -> String {
    let hop_headers = connection_hop_headers(&head.headers);
    let mut out = format!("{} {} HTTP/1.1\r\nHost: {}\r\n", head.method, origin_path, format_host_header(host, port));
    for (name, value) in &head.headers {
        if name.eq_ignore_ascii_case("host")
            || name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case("connection")
            || name.eq_ignore_ascii_case("upgrade")
            || hop_headers.iter().any(|h| name.eq_ignore_ascii_case(h))
        {
            continue;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    out
}

async fn exchange_once(
    mut client: TcpStream,
    mut upstream: TcpStream,
    request: &str,
    early_body: &[u8],
    framing: BodyFraming,
) {
    let (client_read, mut client_write) = client.split();
    let (mut upstream_read, mut upstream_write) = upstream.split();
    let send = async {
        upstream_write.write_all(request.as_bytes()).await?;
        let mut body = BufReader::new(early_body.chain(client_read));
        framing.forward(&mut body, &mut upstream_write).await?;
        tokio::io::copy(&mut body, &mut tokio::io::sink()).await?;
        std::future::pending::<std::io::Result<()>>().await
    };
    let receive = async {
        tokio::io::copy(&mut upstream_read, &mut client_write).await?;
        client_write.shutdown().await
    };
    tokio::select! {
        _ = send => {}
        _ = receive => {}
    }
}

async fn connect(addresses: &[SocketAddr]) -> Option<TcpStream> {
    tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addresses)).await.ok()?.ok()
}

async fn tunnel(
    mut client: TcpStream,
    mut upstream: TcpStream,
    rest: &[u8],
    grant: Option<(&ExchangeDir, &str)>,
) -> std::io::Result<()> {
    client.write_all(ESTABLISHED).await?;
    upstream.write_all(rest).await?;
    relay(client, upstream, grant).await;
    Ok(())
}

async fn relay(mut client: TcpStream, mut upstream: TcpStream, grant: Option<(&ExchangeDir, &str)>) {
    let copy = async {
        let _ = copy_bidirectional(&mut client, &mut upstream).await;
    };
    until_revoked(copy, grant).await;
}

async fn until_revoked(work: impl Future<Output = ()>, grant: Option<(&ExchangeDir, &str)>) {
    let limited = tokio::time::timeout(TUNNEL_TIMEOUT, work);
    match grant {
        Some((exchange, run_id)) => {
            tokio::select! {
                _ = limited => {}
                () = wait_grant_revoked(exchange, run_id) => {}
            }
        }
        None => {
            let _ = limited.await;
        }
    }
}

async fn wait_grant_revoked(exchange: &ExchangeDir, run_id: &str) {
    let mut interval = tokio::time::interval(GRANT_WATCH_INTERVAL);
    interval.tick().await;
    loop {
        interval.tick().await;
        let now = chrono::Utc::now().timestamp();
        let active = exchange.current_grant().is_some_and(|g| g.run_id == run_id && g.is_active(now));
        if !active {
            return;
        }
    }
}

async fn respond(client: &mut TcpStream, status: &str, message: &str) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\n{OWN_ANSWER_HEADER}: 1\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}\n",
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
        let running = tokio::spawn(async move { tunnel(accepted, outgoing, b"early", None).await });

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

    #[tokio::test]
    async fn plain_http_replaces_host_drops_connection_named_headers_and_refuses_upgrade() {
        use crate::application::{GrantRule, GrantSink, ProxyGrant};

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = upstream.local_addr().unwrap().port();
        let up_task = tokio::spawn(async move {
            let (mut conn, _) = upstream.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = conn.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await.unwrap();
            req
        });

        let proxy = start(&[], "127.0.0.1").await;
        let grant = ProxyGrant {
            run_id: "ev-http".into(),
            expires_at: chrono::Utc::now().timestamp() + 60,
            rules: vec![GrantRule {
                host: "host.docker.internal".into(),
                port: up_port,
                allow_plain_http: true,
                allow_internal: true,
            }],
        };
        proxy.exchange.set_grant(&grant).unwrap();

        let upgrade_req = format!(
            "GET http://host.docker.internal:{up_port}/ws HTTP/1.1\r\nHost: host.docker.internal:{up_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"
        );
        assert!(proxy.send(&upgrade_req).await.starts_with("HTTP/1.1 400"));

        let req = format!(
            "GET http://host.docker.internal:{up_port}/check HTTP/1.1\r\nHost: evil.internal\r\nHost: other.internal\r\nConnection: keep-alive, X-Secret-Hop\r\nX-Secret-Hop: dropme\r\nX-Keep: yes\r\n\r\n"
        );
        let resp = proxy.send(&req).await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");

        let forwarded = up_task.await.unwrap();
        let host_lines: Vec<&str> = forwarded.lines().filter(|l| l.to_ascii_lowercase().starts_with("host:")).collect();
        assert_eq!(host_lines, vec![format!("Host: host.docker.internal:{up_port}")]);
        assert!(!forwarded.to_ascii_lowercase().contains("x-secret-hop"), "{forwarded}");
        assert!(forwarded.contains("X-Keep: yes\r\n"), "{forwarded}");

        let head80 = parse_head(b"GET http://example.com/a HTTP/1.1\r\nHost: spoof", Vec::new()).unwrap();
        let req80 = build_plain_http_request(&head80, "example.com", 80, "/a");
        assert!(req80.contains("Host: example.com\r\n"), "{req80}");
        assert!(!req80.contains("example.com:80"), "{req80}");
    }

    #[tokio::test]
    async fn a_second_request_on_a_plain_http_connection_never_reaches_the_upstream() {
        let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let back = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(front.local_addr().unwrap()).await.unwrap();
        let (accepted, _) = front.accept().await.unwrap();
        let outgoing = connect(&[back.local_addr().unwrap()]).await.unwrap();
        let (mut server, _) = back.accept().await.unwrap();
        let running = tokio::spawn(async move {
            exchange_once(accepted, outgoing, "POST / HTTP/1.1\r\n\r\n", b"bo", BodyFraming::Length(4)).await;
        });

        client.write_all(b"dyGET /admin HTTP/1.1\r\nHost: other\r\n\r\n").await.unwrap();
        let mut request = vec![0u8; "POST / HTTP/1.1\r\n\r\nbody".len()];
        server.read_exact(&mut request).await.unwrap();
        assert!(request.ends_with(b"\r\n\r\nbody"));
        let mut extra = [0u8; 1];
        let more = tokio::time::timeout(Duration::from_millis(200), server.read(&mut extra)).await;
        assert!(more.is_err(), "nothing follows the first request");

        server.write_all(b"HTTP/1.1 200 OK\r\n\r\nok").await.unwrap();
        drop(server);
        let mut answer = String::new();
        client.read_to_string(&mut answer).await.unwrap();
        assert!(answer.ends_with("ok"), "{answer}");
        running.await.unwrap();
    }

    #[tokio::test]
    async fn an_ambiguous_body_length_gets_a_400() {
        let proxy = start(&[], "127.0.0.1").await;
        let request = "POST http://a.com/ HTTP/1.1\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert!(proxy.send(request).await.starts_with("HTTP/1.1 400"));
    }

    #[tokio::test]
    async fn grant_only_connect_and_plain_http_close_when_grant_cleared_or_replaced() {
        use crate::application::{GrantRule, GrantSink, ProxyGrant};

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = upstream.local_addr().unwrap().port();
        let (request_arrived, arrived) = tokio::sync::oneshot::channel();
        let up_task = tokio::spawn(async move {
            let (_tunnelled, _) = upstream.accept().await.unwrap();
            let (mut plain, _) = upstream.accept().await.unwrap();
            let mut request = [0u8; 256];
            assert!(plain.read(&mut request).await.unwrap() > 0);
            request_arrived.send(()).unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let proxy = start(&[], "127.0.0.1").await;
        let grant1 = ProxyGrant {
            run_id: "ev-close-1".into(),
            expires_at: chrono::Utc::now().timestamp() + 60,
            rules: vec![GrantRule {
                host: "host.docker.internal".into(),
                port: up_port,
                allow_plain_http: true,
                allow_internal: true,
            }],
        };
        proxy.exchange.set_grant(&grant1).unwrap();

        let mut connect_client = TcpStream::connect(proxy.address).await.unwrap();
        connect_client
            .write_all(format!("CONNECT host.docker.internal:{up_port} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut confirmed = vec![0u8; ESTABLISHED.len()];
        connect_client.read_exact(&mut confirmed).await.unwrap();
        assert_eq!(confirmed, ESTABLISHED);

        let mut http_client = TcpStream::connect(proxy.address).await.unwrap();
        http_client
            .write_all(
                format!("GET http://host.docker.internal:{up_port}/hold HTTP/1.1\r\nHost: host.docker.internal:{up_port}\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();

        arrived.await.unwrap();

        let grant2 = ProxyGrant { run_id: "ev-close-2".into(), ..grant1.clone() };
        proxy.exchange.set_grant(&grant2).unwrap();

        let mut sink1 = Vec::new();
        let mut sink2 = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            let _ = connect_client.read_to_end(&mut sink1).await;
            let _ = http_client.read_to_end(&mut sink2).await;
        })
        .await;
        assert!(closed.is_ok(), "grant-only connections must close within 2 seconds when grant is replaced");
        up_task.abort();
    }

    #[tokio::test]
    async fn allowlisted_tunnel_is_not_cut_when_grant_is_cleared() {
        use crate::application::{GrantRule, GrantSink, ProxyGrant};

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = upstream.local_addr().unwrap();
        let up_task = tokio::spawn(async move {
            let (mut conn, _) = upstream.accept().await.unwrap();
            let mut buf = [0u8; 4];
            conn.read_exact(&mut buf).await.unwrap();
            conn.write_all(&buf).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let exchange = ExchangeDir::new(dir.path().to_path_buf());
        exchange.publish(&["github.com".into()]).unwrap();
        let grant = ProxyGrant {
            run_id: "ev-allow".into(),
            expires_at: chrono::Utc::now().timestamp() + 60,
            rules: vec![GrantRule {
                host: "host.docker.internal".into(),
                port: 3000,
                allow_plain_http: true,
                allow_internal: true,
            }],
        };
        exchange.set_grant(&grant).unwrap();

        let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(front.local_addr().unwrap()).await.unwrap();
        let (accepted, _) = front.accept().await.unwrap();
        let outgoing = connect(&[up_addr]).await.unwrap();
        let running = tokio::spawn(async move { tunnel(accepted, outgoing, b"", None).await });

        let mut confirmed = vec![0u8; ESTABLISHED.len()];
        client.read_exact(&mut confirmed).await.unwrap();
        exchange.clear_grant().unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;

        client.write_all(b"ping").await.unwrap();
        let mut echo = [0u8; 4];
        client.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"ping");
        drop(client);
        up_task.await.unwrap();
        running.await.unwrap().unwrap();
    }
}
