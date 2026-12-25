//! Built-in internet-only egress proxy for sandboxed containers.
//!
//! The sandbox has no direct network path. Inside the container a light
//! forwarder publishes a loopback TCP port that is bridged over a Unix socket
//! to this host-side proxy. Every outbound destination is resolved and checked
//! against a strict public-IP allow list, so private, loopback and other
//! non-internet targets are refused before a connection is attempted.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::{ArchBoatError, Result};

/// Directory holding the host-side proxy socket (mirrored into the container).
pub const CONTAINER_PROXY_DIR: &str = "/tmp/runtime/proxy";
/// Unix socket the container forwarder connects to.
pub const CONTAINER_PROXY_SOCKET: &str = "/tmp/runtime/proxy/egress.sock";
/// Loopback TCP port the container forwarder listens on.
pub const CONTAINER_PROXY_PORT: u16 = 8118;
/// Proxy URL exported to tools inside the container.
pub const CONTAINER_PROXY_URL: &str = "http://127.0.0.1:8118";

/// Maximum number of header bytes accepted from a client.
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Read deadline for the request head.
const HEADER_TIMEOUT: Duration = Duration::from_secs(15);
/// Idle deadline for established HTTP/CONNECT relays so stalled peers do not pin slots forever.
const RELAY_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Deadline for each upstream TCP connect attempt.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const BLOCKED_RESPONSE: &[u8] = b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Type: text/plain\r\n\r\nBlocked by ArchBoat sandbox egress policy\n";
const BAD_GATEWAY_RESPONSE: &[u8] =
    b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Type: text/plain\r\n\r\nUpstream connection failed\n";

/// Create the proxy directory (if needed) and restrict it to the owner.
pub fn ensure_proxy_dir(proxy_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(proxy_dir).map_err(|source| ArchBoatError::Io {
        path: proxy_dir.to_path_buf(),
        source,
    })?;
    set_mode(proxy_dir, 0o700)?;
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|source| {
        ArchBoatError::Io {
            path: path.to_path_buf(),
            source,
        }
    })
}

/// True only for addresses that are publicly routable on the internet.
pub fn is_allowed_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_allowed_public_ipv4(v4),
        IpAddr::V6(v6) => is_allowed_public_ipv6(v6),
    }
}

fn is_allowed_public_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let loopback = o[0] == 127;
    let private =
        o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168);
    let link_local = o[0] == 169 && o[1] == 254;
    let unspecified = o[0] == 0;
    let broadcast = ip == Ipv4Addr::BROADCAST;
    let multicast = (224..=239).contains(&o[0]);
    let cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
    let ietf_protocol = o[0] == 192 && o[1] == 0 && o[2] == 0;
    let test_net = (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113);
    let benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    let reserved = o[0] >= 240;

    !(loopback
        || private
        || link_local
        || unspecified
        || broadcast
        || multicast
        || cgnat
        || ietf_protocol
        || test_net
        || benchmark
        || reserved)
}

fn is_allowed_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_allowed_public_ip(IpAddr::V4(v4));
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let s = ip.segments();
    let unique_local = (s[0] & 0xfe00) == 0xfc00;
    let link_local = (s[0] & 0xffc0) == 0xfe80;
    let documentation = s[0] == 0x2001 && s[1] == 0x0db8;

    (s[0] & 0xe000) == 0x2000
        && s[0] != 0x2002
        && !(s[0] == 0x2001 && s[1] < 0x200)
        && !(unique_local || link_local || documentation)
}

/// A parsed proxy request line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyTarget {
    pub is_connect: bool,
    pub method: String,
    pub host: String,
    pub port: u16,
    pub origin_path: Option<String>,
    pub http_version: String,
}

/// Parse `METHOD TARGET VERSION` from a proxy request line.
pub fn parse_proxy_request_line(line: &str) -> std::result::Result<ProxyTarget, String> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err("empty request line".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("control characters in request line".to_string());
    }

    let mut parts = trimmed.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing method".to_string())?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| "missing request target".to_string())?
        .to_string();
    let http_version = parts
        .next()
        .ok_or_else(|| "missing HTTP version".to_string())?
        .to_string();
    if parts.next().is_some() {
        return Err("too many tokens in request line".to_string());
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(&target, 443)?;
        return Ok(ProxyTarget {
            is_connect: true,
            method,
            host,
            port,
            origin_path: None,
            http_version,
        });
    }

    if !is_http_method(&method) {
        return Err(format!("unsupported proxy method '{method}'"));
    }

    let rest = target
        .strip_prefix("http://")
        .ok_or_else(|| format!("absolute http:// URI required, got '{target}'"))?;
    let split_at = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..split_at];
    let origin_path = if split_at == rest.len() {
        "/".to_string()
    } else if rest[split_at..].starts_with('?') {
        format!("/{}", &rest[split_at..])
    } else {
        rest[split_at..].to_string()
    };

    let (host, port) = split_host_port(authority, 80)?;
    Ok(ProxyTarget {
        is_connect: false,
        method,
        host,
        port,
        origin_path: Some(origin_path),
        http_version,
    })
}

fn is_http_method(method: &str) -> bool {
    ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"]
        .iter()
        .any(|m| method.eq_ignore_ascii_case(m))
}

fn split_host_port(target: &str, default_port: u16) -> std::result::Result<(String, u16), String> {
    if let Some(rest) = target.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("unterminated IPv6 literal in '{target}'"))?;
        if host.is_empty() {
            return Err(format!("empty host in '{target}'"));
        }
        let port = match tail.strip_prefix(':') {
            Some(raw) => parse_port(raw)?,
            None if tail.is_empty() => default_port,
            None => return Err(format!("invalid target '{target}'")),
        };
        return Ok((host.to_string(), port));
    }

    if target.matches(':').count() > 1 {
        return Err(format!("IPv6 literal must be bracketed: '{target}'"));
    }

    match target.split_once(':') {
        Some((host, raw)) => {
            if host.is_empty() {
                return Err(format!("empty host in '{target}'"));
            }
            Ok((host.to_string(), parse_port(raw)?))
        }
        None => {
            if target.is_empty() {
                return Err("empty host".to_string());
            }
            Ok((target.to_string(), default_port))
        }
    }
}

fn parse_port(raw: &str) -> std::result::Result<u16, String> {
    let port: u16 = raw.parse().map_err(|_| format!("invalid port '{raw}'"))?;
    if port == 0 {
        return Err("port 0 is not allowed".to_string());
    }
    Ok(port)
}

/// Resolve `host` and refuse the target unless every address is public.
pub fn resolve_and_validate_target(
    host: &str,
    port: u16,
) -> std::result::Result<Vec<SocketAddr>, String> {
    if port == 0 {
        return Err("port 0 is not allowed".to_string());
    }
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("failed to resolve '{host}': {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for '{host}'"));
    }
    for addr in &addrs {
        if !is_allowed_public_ip(addr.ip()) {
            return Err(format!(
                "address {} for '{host}' is not a public internet address",
                addr.ip()
            ));
        }
    }
    Ok(addrs)
}

/// Host-side listener that relays validated egress traffic over a Unix socket.
pub struct EgressProxyHandle {
    socket_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl EgressProxyHandle {
    /// Bind `proxy_dir/egress.sock` and start accepting connections.
    pub fn start(proxy_dir: &Path) -> Result<Self> {
        ensure_proxy_dir(proxy_dir)?;
        let socket_path = proxy_dir.join("egress.sock");
        if socket_path.exists() {
            std::fs::remove_file(&socket_path).map_err(|source| ArchBoatError::Io {
                path: socket_path.clone(),
                source,
            })?;
        }

        let listener = UnixListener::bind(&socket_path).map_err(|source| ArchBoatError::Io {
            path: socket_path.clone(),
            source,
        })?;
        set_mode(&socket_path, 0o600)?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let accept_flag = Arc::clone(&shutdown);
        let accept_thread = thread::Builder::new()
            .name("archboat-egress-proxy".to_string())
            .spawn(move || {
                for stream in listener.incoming() {
                    if accept_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    match stream {
                        Ok(stream) => {
                            if Arc::strong_count(&accept_flag) >= 66 {
                                continue;
                            }
                            let flag = Arc::clone(&accept_flag);
                            let _ = thread::Builder::new()
                                .name("archboat-egress-client".to_string())
                                .spawn(move || handle_client(stream, &flag));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|source| ArchBoatError::Io {
                path: socket_path.clone(),
                source,
            })?;

        Ok(Self {
            socket_path,
            shutdown,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Stop accepting, wake the accept loop and remove the socket file.
    pub fn stop(&mut self) {
        let Some(handle) = self.accept_thread.take() else {
            return;
        };
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.socket_path);
        let _ = handle.join();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for EgressProxyHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_client(mut client: UnixStream, shutdown: &AtomicBool) {
    if shutdown.load(Ordering::SeqCst) {
        return;
    }
    let _ = client.set_read_timeout(Some(HEADER_TIMEOUT));
    let _ = client.set_write_timeout(Some(HEADER_TIMEOUT));

    let Ok(Some((head, buffered))) = read_request_head(&mut client) else {
        return;
    };

    let first_line = head.split("\r\n").next().unwrap_or_default();
    let Ok(target) = parse_proxy_request_line(first_line) else {
        write_and_close(&mut client, BLOCKED_RESPONSE);
        return;
    };

    let Ok(addrs) = resolve_and_validate_target(&target.host, target.port) else {
        write_and_close(&mut client, BLOCKED_RESPONSE);
        return;
    };

    let mut upstream = None;
    for addr in &addrs {
        if let Ok(stream) = TcpStream::connect_timeout(addr, CONNECT_TIMEOUT) {
            upstream = Some(stream);
            break;
        }
    }
    let Some(upstream) = upstream else {
        write_and_close(&mut client, BAD_GATEWAY_RESPONSE);
        return;
    };

    if target.is_connect {
        relay_connect(client, upstream, &buffered);
    } else {
        relay_http(client, upstream, &target, &head, &buffered);
    }
}

/// Read up to the end of the header block; returns the head and any body bytes
/// that arrived in the same read.
fn read_request_head(stream: &mut UnixStream) -> io::Result<Option<(String, Vec<u8>)>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = find_header_end(&buf) {
            if end > MAX_HEADER_BYTES {
                return Ok(None);
            }
            let body = buf.split_off(end);
            let head = String::from_utf8_lossy(&buf).into_owned();
            return Ok(Some((head, body)));
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Ok(None);
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..read]);
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn write_and_close(client: &mut UnixStream, response: &[u8]) {
    let _ = client.write_all(response);
    let _ = client.flush();
}

fn relay_connect(mut client: UnixStream, mut upstream: TcpStream, buffered: &[u8]) {
    let _ = client.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = client.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = upstream.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = upstream.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));

    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .is_err()
        || client.flush().is_err()
    {
        return;
    }

    // CONNECT carries no request body, but forward anything that arrived with the head.
    if !buffered.is_empty() && upstream.write_all(buffered).is_err() {
        return;
    }

    let Ok(mut upstream_read) = upstream.try_clone() else {
        return;
    };
    let Ok(mut client_write) = client.try_clone() else {
        return;
    };

    let to_upstream = thread::spawn(move || {
        let _ = io::copy(&mut client, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Write);
    });
    let to_client = thread::spawn(move || {
        let _ = io::copy(&mut upstream_read, &mut client_write);
        let _ = client_write.shutdown(Shutdown::Write);
    });
    let _ = to_upstream.join();
    let _ = to_client.join();
}

fn relay_http(
    mut client: UnixStream,
    mut upstream: TcpStream,
    target: &ProxyTarget,
    head: &str,
    buffered: &[u8],
) {
    let _ = client.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = client.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = upstream.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = upstream.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));

    let origin_path = target.origin_path.as_deref().unwrap_or("/");
    let mut request = Vec::with_capacity(head.len() + 64);
    request.extend_from_slice(target.method.as_bytes());
    request.push(b' ');
    request.extend_from_slice(origin_path.as_bytes());
    request.push(b' ');
    request.extend_from_slice(target.http_version.as_bytes());
    request.extend_from_slice(b"\r\n");

    for line in head.split("\r\n").skip(1) {
        if line.is_empty() {
            continue;
        }
        let name = line.split(':').next().unwrap_or_default().trim();
        if name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        request.extend_from_slice(line.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"Connection: close\r\n\r\n");

    request.extend_from_slice(buffered);

    if upstream.write_all(&request).is_err() || upstream.flush().is_err() {
        return;
    }
    let Ok(mut reader) = client.try_clone() else {
        return;
    };
    let Ok(mut writer) = upstream.try_clone() else {
        return;
    };
    let to_upstream = thread::spawn(move || {
        let _ = io::copy(&mut reader, &mut writer);
        let _ = writer.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut upstream, &mut client);
    let _ = client.shutdown(Shutdown::Both);
    let _ = client.flush();
    let _ = to_upstream.join();
}

/// Shell command that publishes the proxy port inside the container.
pub fn build_container_proxy_forwarder_cmd() -> Vec<String> {
    vec![
        "sh".to_string(),
        "-c".to_string(),
        format!(
            "if command -v socat >/dev/null 2>&1 && ! pgrep -f '^socat TCP-LISTEN:{port}' >/dev/null 2>&1; \
             then exec socat TCP-LISTEN:{port},bind=127.0.0.1,reuseaddr,fork UNIX-CONNECT:{socket}; elif ! command -v socat >/dev/null; then exec python3 -c '{fallback}'; fi",
            fallback = include_str!("proxy_forwarder.py"),
            port = CONTAINER_PROXY_PORT,
            socket = CONTAINER_PROXY_SOCKET,
        ),
    ]
}

static SHARED_PROXY: std::sync::Mutex<Option<EgressProxyHandle>> =
    std::sync::Mutex::new(None);

/// Share a listener across GUI commands. A foreground CLI proxy can also own it.
pub fn ensure_running(dir: &Path) -> Result<()> {
    let mut server = SHARED_PROXY
        .lock()
        .map_err(|_| ArchBoatError::Environment("proxy state unavailable".into()))?;
    let socket = dir.join("egress.sock");
    if UnixStream::connect(&socket).is_ok() {
        return Ok(());
    }
    server.take();
    *server = Some(EgressProxyHandle::start(dir)?);
    Ok(())
}

/// Returns true if the current process owns the shared egress proxy listener.
pub fn is_owned_by_current_process() -> bool {
    SHARED_PROXY
        .lock()
        .map(|guard| guard.is_some())
        .unwrap_or(false)
}

/// Stop and remove the shared proxy socket if owned by the current process.
pub fn stop_if_running() {
    if let Ok(mut server) = SHARED_PROXY.lock() {
        server.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_is_allowed_public_ip_blocks_private_loopback_cgnat_and_v4mapped() {
        let blocked = [
            "127.0.0.1",
            "127.255.255.254",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.10.10",
            "0.0.0.0",
            "0.1.2.3",
            "255.255.255.255",
            "224.0.0.1",
            "239.255.255.255",
            "100.64.0.1",
            "100.127.255.254",
            "192.0.0.8",
            "192.0.2.5",
            "198.51.100.7",
            "203.0.113.9",
            "198.18.0.1",
            "198.19.255.254",
            "240.0.0.1",
            "::1",
            "::",
            "ff02::1",
            "fd00::1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.0.1",
            "::ffff:100.64.0.1",
        ];
        for raw in blocked {
            let ip: IpAddr = raw.parse().expect("valid ip");
            assert!(!is_allowed_public_ip(ip), "{raw} must be blocked");
        }

        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "172.32.0.1",
            "100.63.255.255",
            "198.20.0.1",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ];
        for raw in allowed {
            let ip: IpAddr = raw.parse().expect("valid ip");
            assert!(is_allowed_public_ip(ip), "{raw} must be allowed");
        }
    }

    #[test]
    fn test_parse_proxy_request_line_connect_and_http() {
        let connect = parse_proxy_request_line("CONNECT example.com:443 HTTP/1.1").expect("parse");
        assert_eq!(
            connect,
            ProxyTarget {
                is_connect: true,
                method: "CONNECT".to_string(),
                host: "example.com".to_string(),
                port: 443,
                origin_path: None,
                http_version: "HTTP/1.1".to_string(),
            }
        );

        let default_port = parse_proxy_request_line("CONNECT example.com HTTP/1.1").expect("parse");
        assert_eq!(default_port.port, 443);

        let v6 = parse_proxy_request_line("CONNECT [2606:4700::1111]:8443 HTTP/1.1")
            .expect("parse ipv6");
        assert_eq!(v6.host, "2606:4700::1111");
        assert_eq!(v6.port, 8443);

        let get = parse_proxy_request_line("GET http://example.com/path?q=1 HTTP/1.1")
            .expect("parse http");
        assert!(!get.is_connect);
        assert_eq!(get.method, "GET");
        assert_eq!(get.host, "example.com");
        assert_eq!(get.port, 80);
        assert_eq!(get.origin_path.as_deref(), Some("/path?q=1"));

        let root = parse_proxy_request_line("GET http://example.com HTTP/1.1").expect("parse root");
        assert_eq!(root.origin_path.as_deref(), Some("/"));

        let query_only =
            parse_proxy_request_line("GET http://example.com?x=1 HTTP/1.1").expect("parse query");
        assert_eq!(query_only.origin_path.as_deref(), Some("/?x=1"));

        let post = parse_proxy_request_line("POST http://example.com:8080/upload HTTP/1.0")
            .expect("parse");
        assert_eq!(post.port, 8080);
        assert_eq!(post.http_version, "HTTP/1.0");

        for bad in [
            "",
            "GET",
            "GET /relative HTTP/1.1",
            "GET https://example.com/ HTTP/1.1",
            "GET http:// HTTP/1.1",
            "CONNECT example.com:0 HTTP/1.1",
            "CONNECT example.com:99999 HTTP/1.1",
            "CONNECT ::1:80 HTTP/1.1",
            "CONNECT example.com:443 HTTP/1.1 extra",
            "BREW http://example.com/ HTTP/1.1",
        ] {
            assert!(
                parse_proxy_request_line(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert!(parse_proxy_request_line("CONNECT a\u{1}b.com:80 HTTP/1.1").is_err());
    }

    #[test]
    fn test_proxy_server_blocks_loopback_and_private_ips_over_unix_socket() {
        let dir = tempdir().expect("tempdir");
        let mut proxy = EgressProxyHandle::start(dir.path()).expect("start proxy");
        assert_eq!(proxy.socket_path(), dir.path().join("egress.sock"));

        for request in [
            "CONNECT 127.0.0.1:80 HTTP/1.1\r\nHost: 127.0.0.1:80\r\n\r\n",
            "CONNECT 192.168.1.1:443 HTTP/1.1\r\nHost: 192.168.1.1:443\r\n\r\n",
        ] {
            let mut stream = UnixStream::connect(proxy.socket_path()).expect("connect socket");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            stream.write_all(request.as_bytes()).expect("write request");

            let mut response = Vec::new();
            let mut buf = [0u8; 256];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => response.extend_from_slice(&buf[..n]),
                    Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&response);
            assert!(
                text.starts_with("HTTP/1.1 403"),
                "unexpected response for {request:?}: {text}"
            );
        }

        proxy.stop();
        assert!(!dir.path().join("egress.sock").exists());

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path())
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn test_build_container_proxy_forwarder_cmd_avoids_self_match() {
        let cmd = build_container_proxy_forwarder_cmd();
        assert_eq!(cmd.len(), 3);
        assert_eq!(cmd[0], "sh");
        assert_eq!(cmd[1], "-c");

        let script = &cmd[2];
        assert!(script.contains("command -v socat"));
        assert!(script.contains("pgrep -f '^socat TCP-LISTEN:8118'"));
        assert!(!script.contains("pgrep -f 'socat"));
        assert!(script.contains("TCP-LISTEN:8118,bind=127.0.0.1,reuseaddr,fork"));
        assert!(script.contains("UNIX-CONNECT:/tmp/runtime/proxy/egress.sock"));
    }

    #[test]
    fn test_read_request_head_rejects_headers_exceeding_max_header_bytes() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        // Split across a sub-1024 boundary so the final 1024-byte read lands strictly above MAX_HEADER_BYTES.
        let prefix = b"GET http://example.com/ HTTP/1.1\r\nX-Pad: ";
        let pad_len = MAX_HEADER_BYTES - prefix.len() + 64;
        let suffix = format!("{}\r\n\r\n", "a".repeat(pad_len));
        let handle = thread::spawn(move || {
            let _ = writer.write_all(prefix);
            let _ = writer.flush();
            thread::sleep(Duration::from_millis(10));
            let _ = writer.write_all(suffix.as_bytes());
        });
        let parsed = read_request_head(&mut reader).unwrap();
        handle.join().unwrap();
        assert!(
            parsed.is_none(),
            "request head exceeding MAX_HEADER_BYTES must be rejected"
        );
    }

    #[test]
    fn test_shared_proxy_ensure_and_stop_cleans_socket() {
        let dir = tempdir().expect("tempdir");
        ensure_running(dir.path()).expect("ensure_running");
        assert!(is_owned_by_current_process());
        assert!(dir.path().join("egress.sock").exists());
        stop_if_running();
        assert!(!is_owned_by_current_process());
        assert!(!dir.path().join("egress.sock").exists());
    }
}
