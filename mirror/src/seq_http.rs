use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const CHAIN_ID_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqTarget {
    pub host: String,
    pub port: u16,
    pub path: String,
    pub tls: bool,
}

enum SeqStream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

pub struct SeqConn {
    pub peer: SocketAddr,
    target: SeqTarget,
    stream: SeqStream,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcResponse {
    pub status: u16,
    pub text: String,
    pub keep_alive: bool,
}

pub fn unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

pub fn parse_seq_url(url: &str) -> Option<SeqTarget> {
    let u = url::Url::parse(url).ok()?;
    let tls = match u.scheme() {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    let host = u.host_str()?.to_string();
    if host.is_empty() {
        return None;
    }
    let port = u.port().unwrap_or(if tls { 443 } else { 80 });
    let mut path = u.path().to_string();
    if path.is_empty() {
        path = "/".into();
    }
    if let Some(q) = u.query() {
        path.push('?');
        path.push_str(q);
    }
    Some(SeqTarget {
        host,
        port,
        path,
        tls,
    })
}

pub fn http1_post(host: &str, path: &str, body: &[u8]) -> Vec<u8> {
    http1_post_extra(host, path, body, &[])
}

pub fn http1_post_extra(host: &str, path: &str, body: &[u8], extra: &[(&str, &str)]) -> Vec<u8> {
    let path = if path.is_empty() { "/" } else { path };
    let mut out = Vec::with_capacity(160 + body.len());
    out.extend_from_slice(b"POST ");
    out.extend_from_slice(path.as_bytes());
    out.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    out.extend_from_slice(host.as_bytes());
    out.extend_from_slice(b"\r\nContent-Type: application/json\r\nContent-Length: ");
    out.extend_from_slice(body.len().to_string().as_bytes());
    out.extend_from_slice(b"\r\nConnection: keep-alive\r\n");
    for (k, v) in extra {
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

pub fn pick_fastest(measured: &[(SocketAddr, u64)], pin: Option<IpAddr>) -> Option<SocketAddr> {
    if let Some(ip) = pin {
        if let Some((addr, _)) = measured.iter().find(|(a, _)| a.ip() == ip) {
            return Some(*addr);
        }
        let port = measured.first().map(|a| a.0.port()).unwrap_or(443);
        return Some(SocketAddr::new(ip, port));
    }
    measured
        .iter()
        .min_by_key(|(_, rtt)| *rtt)
        .map(|(addr, _)| *addr)
}

pub fn pin_from_env() -> Option<IpAddr> {
    let raw = std::env::var("MIRROR_SEQUENCER_PIN").ok()?;
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    s.parse().ok()
}

pub fn resolve_and_pick(target: &SeqTarget) -> Option<SocketAddr> {
    resolve_ranked(target).into_iter().next()
}

/// Every A record of the sequencer host, ranked by connect+ping RTT, best first.
/// A `MIRROR_SEQUENCER_PIN` IP always ranks first; the rest follow by RTT so the
/// hedge still has a second node. Nodes that fail to answer are dropped. Uses
/// throwaway connections; never touches the pool.
pub fn resolve_ranked(target: &SeqTarget) -> Vec<SocketAddr> {
    let pin = pin_from_env().map(|ip| SocketAddr::new(ip, target.port));
    let addrs = (target.host.as_str(), target.port)
        .to_socket_addrs()
        .map(|it| it.collect::<Vec<_>>())
        .unwrap_or_default();
    let mut measured: Vec<(SocketAddr, u64)> = Vec::new();
    if addrs.len() > 1 {
        for addr in &addrs {
            let t0 = Instant::now();
            if let Ok(mut c) = SeqConn::connect(target, *addr) {
                if c.ping() {
                    measured.push((*addr, t0.elapsed().as_nanos() as u64));
                }
            }
        }
        measured.sort_by_key(|(_, rtt)| *rtt);
    }
    let mut ranked: Vec<SocketAddr> = measured.iter().map(|(a, _)| *a).collect();
    if ranked.is_empty() {
        ranked = addrs;
    }
    rank_with_pin(ranked, pin)
}

/// Pin goes first (deduplicated); everything else keeps its RTT order behind it.
pub fn rank_with_pin(mut ranked: Vec<SocketAddr>, pin: Option<SocketAddr>) -> Vec<SocketAddr> {
    if let Some(p) = pin {
        ranked.retain(|a| a.ip() != p.ip());
        ranked.insert(0, p);
    }
    ranked
}

impl SeqConn {
    pub fn connect(target: &SeqTarget, peer: SocketAddr) -> io::Result<Self> {
        let tcp = TcpStream::connect_timeout(&peer, CONNECT_TIMEOUT)?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(Duration::from_secs(8)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(8)))?;
        let stream = if target.tls {
            SeqStream::Tls(Box::new(tls_wrap(tcp, &target.host)?))
        } else {
            SeqStream::Plain(tcp)
        };
        Ok(Self {
            peer,
            target: target.clone(),
            stream,
        })
    }

    pub fn write_body(&mut self, json: &str) -> io::Result<()> {
        self.write_body_extra(json, &[])
    }

    pub fn write_body_extra(&mut self, json: &str, extra: &[(&str, &str)]) -> io::Result<()> {
        let req = http1_post_extra(&self.target.host, &self.target.path, json.as_bytes(), extra);
        self.write_all(&req)?;
        self.flush()
    }

    pub fn read_rpc(&mut self) -> io::Result<(u16, String)> {
        let r = self.read_rpc_full()?;
        Ok((r.status, r.text))
    }

    /// One response, fully consumed. `keep_alive` is false when the server
    /// said `Connection: close`, so the caller must not reuse this socket.
    pub fn read_rpc_full(&mut self) -> io::Result<RpcResponse> {
        let header = read_headers(self)?;
        let status = parse_status(&header)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "status"))?;
        let n = content_length(&header).unwrap_or(0);
        let mut body = vec![0u8; n];
        if n > 0 {
            self.read_exact(&mut body)?;
        }
        let text = String::from_utf8(body)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "utf8"))?;
        Ok(RpcResponse {
            status,
            text,
            keep_alive: !connection_close(&header),
        })
    }

    pub fn ping(&mut self) -> bool {
        if self.write_body(CHAIN_ID_BODY).is_err() {
            return false;
        }
        matches!(self.read_rpc(), Ok((status, _)) if (200..300).contains(&status))
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match &mut self.stream {
            SeqStream::Plain(s) => s.write_all(buf),
            SeqStream::Tls(s) => s.write_all(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.stream {
            SeqStream::Plain(s) => s.flush(),
            SeqStream::Tls(s) => s.flush(),
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.stream {
            SeqStream::Plain(s) => s.read(buf),
            SeqStream::Tls(s) => s.read(buf),
        }
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
        match &mut self.stream {
            SeqStream::Plain(s) => s.read_exact(buf),
            SeqStream::Tls(s) => s.read_exact(buf),
        }
    }
}

impl Read for SeqConn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        SeqConn::read(self, buf)
    }
}

fn tls_wrap(
    tcp: TcpStream,
    host: &str,
) -> io::Result<rustls::StreamOwned<rustls::ClientConnection, TcpStream>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "server name"))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), name)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    Ok(rustls::StreamOwned::new(conn, tcp))
}

fn read_headers(stream: &mut SeqConn) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    loop {
        if stream.read(&mut b)? == 0 {
            break;
        }
        buf.push(b[0]);
        if buf.len() >= 4 && buf[buf.len() - 4..] == *b"\r\n\r\n" {
            break;
        }
        if buf.len() > 16_384 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "headers"));
        }
    }
    if buf.len() < 4 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "headers"));
    }
    Ok(buf)
}

fn parse_status(headers: &[u8]) -> Option<u16> {
    let line = headers.split(|&c| c == b'\n').next()?;
    let s = std::str::from_utf8(line).ok()?.trim();
    let mut parts = s.split_whitespace();
    parts.next()?;
    parts.next()?.parse().ok()
}

fn content_length(headers: &[u8]) -> Option<usize> {
    header_value(headers, "content-length")?.parse().ok()
}

fn connection_close(headers: &[u8]) -> bool {
    header_value(headers, "connection")
        .map(|v| v.eq_ignore_ascii_case("close"))
        .unwrap_or(false)
}

fn header_value(headers: &[u8], name: &str) -> Option<String> {
    let text = std::str::from_utf8(headers).ok()?;
    for line in text.split("\r\n") {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(name) {
            return Some(v.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn http1_post_sets_content_length_not_chunked() {
        let body = br#"{"jsonrpc":"2.0","id":1}"#;
        let req = http1_post("seq.example", "/", body);
        let s = String::from_utf8(req).unwrap();
        assert!(s.starts_with("POST / HTTP/1.1\r\n"));
        assert!(s.contains(&format!("Content-Length: {}\r\n", body.len())));
        assert!(!s.to_ascii_lowercase().contains("chunked"));
        assert!(s.ends_with("\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1}"));
    }

    #[test]
    fn http1_post_extra_adds_authorization_and_stays_content_length() {
        let body = br#"{"jsonrpc":"2.0","id":1}"#;
        let req = http1_post_extra(
            "us.robinhood.blockrazor.io",
            "/",
            body,
            &[("Authorization", "Bearer tokentokentoken1")],
        );
        let s = String::from_utf8(req).unwrap();
        assert!(s.starts_with("POST / HTTP/1.1\r\n"));
        assert!(s.contains("Authorization: Bearer tokentokentoken1\r\n"));
        assert!(s.contains(&format!("Content-Length: {}\r\n", body.len())));
        assert!(!s.to_ascii_lowercase().contains("chunked"));
        assert!(s.ends_with("\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1}"));
        let plain = http1_post("us.robinhood.blockrazor.io", "/", body);
        assert!(!String::from_utf8(plain).unwrap().contains("Authorization"));
    }

    #[test]
    fn pick_fastest_takes_min_rtt_unless_pinned() {
        let a: SocketAddr = "3.142.9.34:443".parse().unwrap();
        let b: SocketAddr = "3.136.74.196:443".parse().unwrap();
        assert_eq!(pick_fastest(&[(a, 590_000), (b, 2_360_000)], None), Some(a));
        assert_eq!(pick_fastest(&[(a, 590_000), (b, 1)], Some(b.ip())), Some(b));
        let c: IpAddr = "3.141.111.43".parse().unwrap();
        assert_eq!(pick_fastest(&[(a, 1)], Some(c)).map(|s| s.ip()), Some(c));
    }

    #[test]
    fn connection_close_header_is_case_insensitive() {
        assert!(connection_close(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n"
        ));
        assert!(connection_close(
            b"HTTP/1.1 200 OK\r\nconnection: Close\r\nContent-Length: 2\r\n\r\n"
        ));
        assert!(!connection_close(
            b"HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\n"
        ));
        assert!(!connection_close(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n"
        ));
        assert_eq!(
            content_length(b"HTTP/1.1 200 OK\r\ncontent-length: 17\r\n\r\n"),
            Some(17)
        );
    }

    #[test]
    fn read_rpc_full_reports_keep_alive_from_header() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            let _ = s.read(&mut buf);
            let body = r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        });
        let target = SeqTarget {
            host: "127.0.0.1".into(),
            port: addr.port(),
            path: "/".into(),
            tls: false,
        };
        let mut c = SeqConn::connect(&target, addr).unwrap();
        c.write_body(CHAIN_ID_BODY).unwrap();
        let first = c.read_rpc_full().unwrap();
        assert_eq!(first.status, 200);
        assert!(first.keep_alive, "no Connection header means keep-alive");
        c.write_body(CHAIN_ID_BODY).unwrap();
        let second = c.read_rpc_full().unwrap();
        assert!(!second.keep_alive, "Connection: close must be reported");
        assert!(second.text.contains("result"));
    }

    #[test]
    fn resolve_ranked_puts_pin_first_and_keeps_the_rest_for_the_hedge() {
        let a: SocketAddr = "3.142.9.34:443".parse().unwrap();
        let b: SocketAddr = "3.136.74.196:443".parse().unwrap();
        let c: SocketAddr = "3.141.111.43:443".parse().unwrap();
        // No pin: RTT order untouched.
        assert_eq!(rank_with_pin(vec![a, b, c], None), vec![a, b, c]);
        // Pin already in the set: moves to the front, no duplicate, rest keep order.
        assert_eq!(rank_with_pin(vec![a, b, c], Some(c)), vec![c, a, b]);
        // Pin outside the set: inserted first, every resolved node survives as hedge.
        let d: SocketAddr = "10.0.0.1:443".parse().unwrap();
        assert_eq!(rank_with_pin(vec![a, b], Some(d)), vec![d, a, b]);
        // Single A record (loopback in tests) still yields exactly one node.
        let target = SeqTarget {
            host: "127.0.0.1".into(),
            port: 9,
            path: "/".into(),
            tls: false,
        };
        let one = resolve_ranked(&target);
        assert_eq!(one.len(), 1);
        assert!(one[0].ip().is_loopback());
    }

    #[test]
    fn parse_seq_url_http_and_https() {
        let h = parse_seq_url("http://127.0.0.1:9/seq").unwrap();
        assert_eq!(h.host, "127.0.0.1");
        assert_eq!(h.port, 9);
        assert_eq!(h.path, "/seq");
        assert!(!h.tls);
        let s = parse_seq_url("https://example.invalid").unwrap();
        assert_eq!(s.host, "example.invalid");
        assert_eq!(s.port, 443);
        assert_eq!(s.path, "/");
        assert!(s.tls);
        assert!(parse_seq_url("ws://127.0.0.1/feed").is_none());
    }

    #[test]
    fn seq_conn_stamps_write_before_delayed_reply() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            let _ = s.read(&mut buf);
            std::thread::sleep(Duration::from_millis(30));
            let hash = format!("0x{}", "ab".repeat(32));
            let body = format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{hash}"}}"#);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        });
        let target = SeqTarget {
            host: "127.0.0.1".into(),
            port: addr.port(),
            path: "/".into(),
            tls: false,
        };
        let mut c = SeqConn::connect(&target, addr).unwrap();
        c.write_body(
            r#"{"jsonrpc":"2.0","id":1,"method":"eth_sendRawTransaction","params":["0x02"]}"#,
        )
        .unwrap();
        let write_ns = unix_ns();
        let (status, text) = c.read_rpc().unwrap();
        let done_ns = unix_ns();
        assert_eq!(status, 200);
        assert!(text.contains("result"));
        assert!(done_ns >= write_ns);
        assert!(c.peer.ip().is_loopback());
    }
}
