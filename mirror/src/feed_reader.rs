//! Blocking WebSocket client for the Direct/Ultra sequencer feed.
//! Token never appears in `Debug` or error strings.

use crate::url::{feed_url, DirectTokenError, FeedTier, DIRECT_FEED_HOST};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown as NetShutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedReaderKind {
    Blocking,
    Tokio,
}

pub fn parse_feed_reader(raw: &str) -> FeedReaderKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tokio" => FeedReaderKind::Tokio,
        _ => FeedReaderKind::Blocking,
    }
}

pub fn kind_from_env() -> FeedReaderKind {
    parse_feed_reader(&std::env::var("MIRROR_FEED_READER").unwrap_or_default())
}

#[derive(Debug)]
pub struct WsMessage {
    pub payload: Vec<u8>,
    pub first_byte: Instant,
    pub first_byte_unix_ns: u64,
    pub frame_done: Instant,
    pub frame_done_unix_ns: u64,
}

fn unix_now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let t = unix_now_ns().to_le_bytes();
    let mask = [t[0], t[1], t[2], t[3]];
    let n = payload.len();
    let mut out = Vec::with_capacity(14 + n);
    out.push(0x80 | opcode);
    if n < 126 {
        out.push(0x80 | n as u8);
    } else if n < 65536 {
        out.push(0x80 | 126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

pub fn write_ping<S: Write>(stream: &mut S, payload: &[u8]) -> io::Result<()> {
    stream.write_all(&client_frame(0x9, payload))?;
    stream.flush()
}

fn write_pong<S: Write>(stream: &mut S, payload: &[u8]) -> io::Result<()> {
    stream.write_all(&client_frame(0xA, payload))?;
    stream.flush()
}

pub fn handshake<S: Read + Write>(stream: &mut S, host: &str, path: &str) -> io::Result<()> {
    let mut key = [0u8; 16];
    let t = unix_now_ns().to_le_bytes();
    key[..8].copy_from_slice(&t);
    key[8..].copy_from_slice(&t);
    let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key);
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key_b64}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    loop {
        stream.read_exact(&mut b)?;
        buf.push(b[0]);
        if buf.len() >= 4 && buf[buf.len() - 4..] == *b"\r\n\r\n" {
            break;
        }
        if buf.len() > 16_384 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "feed handshake failed"));
        }
    }
    let head = std::str::from_utf8(&buf).unwrap_or("");
    let status = head.split('\r').next().unwrap_or("");
    if !status.contains("101") {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "feed handshake failed"));
    }
    let _ = path;
    Ok(())
}

struct RawFrame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn take_frame(buf: &mut Vec<u8>) -> Option<RawFrame> {
    if buf.len() < 2 {
        return None;
    }
    let b0 = buf[0];
    let b1 = buf[1];
    let mut hl = 2usize;
    let mut ln = (b1 & 0x7f) as usize;
    if ln == 126 {
        if buf.len() < 4 {
            return None;
        }
        ln = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        hl = 4;
    } else if ln == 127 {
        if buf.len() < 10 {
            return None;
        }
        ln = u64::from_be_bytes(buf[2..10].try_into().ok()?) as usize;
        hl = 10;
    }
    if b1 & 0x80 != 0 {
        hl += 4;
    }
    if buf.len() < hl + ln {
        return None;
    }
    let mut payload = buf[hl..hl + ln].to_vec();
    if b1 & 0x80 != 0 {
        let mask = buf[hl - 4..hl].to_vec();
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    buf.drain(..hl + ln);
    Some(RawFrame {
        fin: b0 & 0x80 != 0,
        opcode: b0 & 0x0f,
        payload,
    })
}

pub struct WsIo<S> {
    stream: S,
    buf: Vec<u8>,
}

impl<S: Read + Write> WsIo<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            buf: Vec::new(),
        }
    }

    pub fn write_ping(&mut self, payload: &[u8]) -> io::Result<()> {
        write_ping(&mut self.stream, payload)
    }

    pub fn read_message(&mut self) -> io::Result<WsMessage> {
        let mut tmp = [0u8; 4096];
        let mut parts: Vec<u8> = Vec::new();
        let mut first: Option<(Instant, u64)> = None;
        loop {
            while let Some(frame) = take_frame(&mut self.buf) {
                match frame.opcode {
                    0x9 => write_pong(&mut self.stream, &frame.payload)?,
                    0xA => {}
                    0x8 => {
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            "feed closed",
                        ));
                    }
                    0x1 | 0x2 => {
                        if first.is_none() {
                            first = Some((Instant::now(), unix_now_ns()));
                        }
                        parts = frame.payload;
                        if frame.fin {
                            let (first_byte, first_byte_unix_ns) = first.unwrap();
                            return Ok(WsMessage {
                                payload: parts,
                                first_byte,
                                first_byte_unix_ns,
                                frame_done: Instant::now(),
                                frame_done_unix_ns: unix_now_ns(),
                            });
                        }
                    }
                    0x0 => {
                        parts.extend_from_slice(&frame.payload);
                        if frame.fin {
                            let (first_byte, first_byte_unix_ns) =
                                first.unwrap_or_else(|| (Instant::now(), unix_now_ns()));
                            return Ok(WsMessage {
                                payload: parts,
                                first_byte,
                                first_byte_unix_ns,
                                frame_done: Instant::now(),
                                frame_done_unix_ns: unix_now_ns(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            let n = self.stream.read(&mut tmp)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "feed closed"));
            }
            if first.is_none() {
                first = Some((Instant::now(), unix_now_ns()));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }
}

pub fn read_message<S: Read + Write>(stream: S) -> io::Result<WsMessage> {
    WsIo::new(stream).read_message()
}

pub struct FeedTarget {
    host: String,
    port: u16,
    path: String,
    tls: bool,
}

impl fmt::Debug for FeedTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeedTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("path", &"<redacted>")
            .field("tls", &self.tls)
            .finish()
    }
}

pub fn target_from_token(token: &str, tier: FeedTier) -> Result<FeedTarget, DirectTokenError> {
    let _ = feed_url(token, tier)?;
    let path = match tier {
        FeedTier::Direct => format!("/ws/direct/{token}"),
        FeedTier::Ultra => format!("/ws/direct/ultra/{token}"),
    };
    Ok(FeedTarget {
        host: DIRECT_FEED_HOST.to_string(),
        port: 443,
        path,
        tls: true,
    })
}

enum FeedStream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for FeedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for FeedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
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
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "feed connect failed"))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), name)
        .map_err(|_| io::Error::new(io::ErrorKind::Other, "feed connect failed"))?;
    Ok(rustls::StreamOwned::new(conn, tcp))
}

pub struct Shutdown {
    tcp: TcpStream,
}

impl Shutdown {
    pub fn shutdown(&self) {
        let _ = self.tcp.shutdown(NetShutdown::Both);
    }
}

pub struct WsConn {
    io: WsIo<FeedStream>,
    raw: TcpStream,
    host: String,
    path: String,
}

impl WsConn {
    pub fn read_message(&mut self) -> io::Result<WsMessage> {
        self.io.read_message()
    }

    pub fn write_ping(&mut self, payload: &[u8]) -> io::Result<()> {
        self.io.write_ping(payload)
    }

    pub fn shutdown(&self) {
        let _ = self.raw.shutdown(NetShutdown::Both);
    }

    pub fn shutdown_handle(&self) -> Shutdown {
        Shutdown {
            tcp: self
                .raw
                .try_clone()
                .expect("clone tcp for shutdown"),
        }
    }

    pub fn handshake(&mut self) -> io::Result<()> {
        handshake(&mut self.io.stream, &self.host, &self.path)
    }
}

pub fn connect(target: &FeedTarget) -> io::Result<WsConn> {
    let addr = (target.host.as_str(), target.port)
        .to_socket_addrs()
        .and_then(|mut it| {
            it.next()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "feed connect failed"))
        })
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "feed connect failed"))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
        .map_err(|_| io::Error::new(io::ErrorKind::ConnectionRefused, "feed connect failed"))?;
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
    let raw = tcp
        .try_clone()
        .map_err(|_| io::Error::new(io::ErrorKind::Other, "feed connect failed"))?;
    let stream = if target.tls {
        FeedStream::Tls(Box::new(tls_wrap(tcp, &target.host)?))
    } else {
        FeedStream::Plain(tcp)
    };
    Ok(WsConn {
        io: WsIo::new(stream),
        raw,
        host: target.host.clone(),
        path: target.path.clone(),
    })
}

pub fn run_forever(
    target: FeedTarget,
    on_text: impl FnMut(WsMessage) -> bool,
    stop: &AtomicBool,
    socket_id: u8,
) -> io::Result<()> {
    run_forever_on(target, on_text, stop, socket_id, None)
}

pub fn run_forever_on(
    target: FeedTarget,
    mut on_text: impl FnMut(WsMessage) -> bool,
    stop: &AtomicBool,
    socket_id: u8,
    slot: Option<&Mutex<Option<Shutdown>>>,
) -> io::Result<()> {
    let _ = socket_id;
    let mut delay = Duration::from_millis(250);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match run_once(&target, &mut on_text, stop, slot) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if e.to_string().contains("detect worker gone") {
                    return Err(e);
                }
                eprintln!("feed reconnect");
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(2000));
            }
        }
    }
}

fn run_once(
    target: &FeedTarget,
    on_text: &mut impl FnMut(WsMessage) -> bool,
    stop: &AtomicBool,
    slot: Option<&Mutex<Option<Shutdown>>>,
) -> io::Result<()> {
    let mut conn = connect(target)?;
    if let Some(slot) = slot {
        if let Ok(mut g) = slot.lock() {
            *g = Some(conn.shutdown_handle());
        }
    }
    conn.handshake()?;
    let _ = conn.raw.set_read_timeout(Some(Duration::from_secs(20)));
    let mut last = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match conn.read_message() {
            Ok(msg) => {
                last = Instant::now();
                if !on_text(msg) {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "detect worker gone"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::WouldBlock => {
                if last.elapsed() >= Duration::from_secs(20) {
                    let _ = conn.write_ping(&[]);
                    last = Instant::now();
                }
            }
            Err(e) => {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                return Err(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    fn ws_unmasked(opcode: u8, fin: bool, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(if fin { 0x80 } else { 0 } | opcode);
        let n = payload.len();
        if n < 126 {
            out.push(n as u8);
        } else if n < 65536 {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    fn accept_one(listener: &TcpListener) -> std::net::TcpStream {
        let (s, _) = listener.accept().unwrap();
        s
    }

    fn read_http_headers(s: &mut std::net::TcpStream) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut b = [0u8; 1];
        loop {
            s.read_exact(&mut b).unwrap();
            buf.push(b[0]);
            if buf.len() >= 4 && buf[buf.len() - 4..] == *b"\r\n\r\n" {
                break;
            }
        }
        buf
    }

    fn reply_101(s: &mut std::net::TcpStream) {
        s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
            .unwrap();
        s.flush().unwrap();
    }

    #[test]
    fn parse_feed_reader_defaults_blocking() {
        assert_eq!(parse_feed_reader(""), FeedReaderKind::Blocking);
        assert_eq!(parse_feed_reader(" blocking "), FeedReaderKind::Blocking);
        assert_eq!(parse_feed_reader("tokio"), FeedReaderKind::Tokio);
        assert_eq!(parse_feed_reader("junk"), FeedReaderKind::Blocking);
    }

    #[test]
    fn handshake_rejects_non_101() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        let err = handshake(&mut c, "127.0.0.1", "/ws/direct/ultra/secretTok0123456789ab").unwrap_err();
        let s = format!("{err:?}{err}");
        assert!(s.to_ascii_lowercase().contains("handshake"), "{s}");
        assert!(!s.contains("secretTok"));
    }

    #[test]
    fn handshake_accepts_101() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            reply_101(&mut s);
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        handshake(&mut c, "127.0.0.1", "/ws/direct/x").unwrap();
    }

    #[test]
    fn reads_single_text_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            reply_101(&mut s);
            s.write_all(&ws_unmasked(1, true, b"hi")).unwrap();
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        handshake(&mut c, "127.0.0.1", "/").unwrap();
        let msg = read_message(&mut c).unwrap();
        assert_eq!(msg.payload, b"hi");
        assert!(msg.first_byte_unix_ns <= msg.frame_done_unix_ns);
    }

    #[test]
    fn reads_fragmented_text() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            reply_101(&mut s);
            s.write_all(&ws_unmasked(1, false, b"hel")).unwrap();
            s.write_all(&ws_unmasked(0, true, b"lo")).unwrap();
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        handshake(&mut c, "127.0.0.1", "/").unwrap();
        let msg = read_message(&mut c).unwrap();
        assert_eq!(msg.payload, b"hello");
    }

    #[test]
    fn reads_16bit_and_64bit_lengths() {
        let mid = vec![b'x'; 200];
        let big = vec![b'y'; 70_000];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn({
            let mid = mid.clone();
            let big = big.clone();
            move || {
                let mut s = accept_one(&listener);
                let _ = read_http_headers(&mut s);
                reply_101(&mut s);
                s.write_all(&ws_unmasked(1, true, &mid)).unwrap();
                s.write_all(&ws_unmasked(1, true, &big)).unwrap();
            }
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        handshake(&mut c, "127.0.0.1", "/").unwrap();
        let mut io = WsIo::new(&mut c);
        assert_eq!(io.read_message().unwrap().payload, mid);
        assert_eq!(io.read_message().unwrap().payload, big);
    }

    #[test]
    fn ping_is_answered_with_same_payload() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            reply_101(&mut s);
            s.write_all(&ws_unmasked(9, true, b"abc")).unwrap();
            s.write_all(&ws_unmasked(1, true, b"ok")).unwrap();
            let mut buf = vec![0u8; 64];
            let n = s.read(&mut buf).unwrap();
            tx.send(buf[..n].to_vec()).unwrap();
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        handshake(&mut c, "127.0.0.1", "/").unwrap();
        let msg = read_message(&mut c).unwrap();
        assert_eq!(msg.payload, b"ok");
        let raw = rx.recv().unwrap();
        assert_eq!(raw[0] & 0x0f, 0x0a, "pong opcode");
        let masked = raw[1] & 0x80 != 0;
        assert!(masked, "client frames must be masked");
        let ln = (raw[1] & 0x7f) as usize;
        let mask = &raw[2..6];
        let payload: Vec<u8> = raw[6..6 + ln]
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ mask[i % 4])
            .collect();
        assert_eq!(payload, b"abc");
    }

    #[test]
    fn server_close_is_err() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            reply_101(&mut s);
            s.write_all(&ws_unmasked(8, true, b"")).unwrap();
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        handshake(&mut c, "127.0.0.1", "/").unwrap();
        let err = read_message(&mut c).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn assembly_stamp_sees_gaps() {
        let payload = vec![b'z'; 64 * 1024];
        let frame = ws_unmasked(1, true, &payload);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            reply_101(&mut s);
            ready_tx.send(()).unwrap();
            for chunk in frame.chunks(4096) {
                s.write_all(chunk).unwrap();
                s.flush().unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        handshake(&mut c, "127.0.0.1", "/").unwrap();
        ready_rx.recv().unwrap();
        let t0 = Instant::now();
        let msg = read_message(&mut c).unwrap();
        assert_eq!(msg.payload.len(), payload.len());
        assert!(
            msg.frame_done.duration_since(msg.first_byte) >= Duration::from_millis(15),
            "assembly {:?}",
            msg.frame_done.duration_since(msg.first_byte)
        );
        assert!(t0.elapsed() >= Duration::from_millis(15));
    }

    #[test]
    fn errors_do_not_contain_a_token() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        let err = handshake(
            &mut c,
            "127.0.0.1",
            "/ws/direct/ultra/AaaabbbbCcccDdddEeeeFfffGgggHhhh",
        )
        .unwrap_err();
        let s = format!("{err:?}{err}");
        assert!(!s.contains("Aaaabbbb"));
        assert!(!s.contains("ultra"));
    }

    #[test]
    fn target_debug_hides_token() {
        let t = target_from_token("AaaabbbbCcccDdddEeeeFfffGgggHhhh", crate::url::FeedTier::Ultra)
            .unwrap();
        assert!(t.path.contains("Aaaabbbb"));
        assert!(!format!("{t:?}").contains("Aaaabbbb"));
    }

    #[test]
    fn target_from_token_rejects_short() {
        assert!(target_from_token("short", crate::url::FeedTier::Direct).is_err());
    }

    #[test]
    fn run_forever_delivers_one_text_and_stops() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            reply_101(&mut s);
            s.write_all(&ws_unmasked(1, true, b"hello")).unwrap();
            s.write_all(&ws_unmasked(8, true, b"")).unwrap();
        });
        let target = FeedTarget {
            host: "127.0.0.1".into(),
            port: addr.port(),
            path: "/".into(),
            tls: false,
        };
        let got = std::sync::Arc::new(std::sync::Mutex::new(None::<Vec<u8>>));
        let stop = std::sync::atomic::AtomicBool::new(false);
        let got2 = std::sync::Arc::clone(&got);
        let r = run_forever(
            target,
            |msg| {
                *got2.lock().unwrap() = Some(msg.payload.clone());
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                true
            },
            &stop,
            0,
        );
        assert!(
            r.is_ok() || r.as_ref().unwrap_err().kind() == io::ErrorKind::ConnectionAborted,
            "{r:?}"
        );
        assert_eq!(got.lock().unwrap().as_deref(), Some(b"hello".as_slice()));
    }

    #[test]
    fn shutdown_unblocks_read() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = accept_one(&listener);
            let _ = read_http_headers(&mut s);
            reply_101(&mut s);
            std::thread::sleep(Duration::from_secs(5));
        });
        let target = FeedTarget {
            host: "127.0.0.1".into(),
            port: addr.port(),
            path: "/".into(),
            tls: false,
        };
        let mut conn = connect(&target).unwrap();
        conn.handshake().unwrap();
        let stop = conn.shutdown_handle();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            stop.shutdown();
        });
        let t0 = Instant::now();
        let err = conn.read_message().unwrap_err();
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "shutdown must unblock before the 30s read timeout; got {:?} {:?}",
            t0.elapsed(),
            err
        );
    }
}
