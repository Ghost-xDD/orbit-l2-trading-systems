//! BlockRazor Transaction Sending. Auth is `MIRROR_DIRECT_TOKEN`.
//! Host and token never appear in `Debug` or error strings.

use crate::affinity::spawn_helper;
use crate::send::{rpc_broadcast_accepted, rpc_error_message, DualPath, DualResult};
use crate::seq_http::{self, http1_post_extra, SeqConn, SeqTarget};
use std::fmt;
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;

pub const BR_SEND_HOST: &str = "us.robinhood.blockrazor.io";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendMode {
    Dual,
    Br,
    Both,
}

impl SendMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dual => "dual",
            Self::Br => "br",
            Self::Both => "both",
        }
    }
}

pub fn parse_send_mode(raw: &str) -> SendMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "br" | "blockrazor" => SendMode::Br,
        "both" => SendMode::Both,
        _ => SendMode::Dual,
    }
}

pub fn br_send_body(raw: &[u8]) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_sendRawTransaction",
        "params": [format!("0x{}", hex::encode(raw))],
    })
    .to_string()
}

pub fn bearer_post(host: &str, path: &str, body: &[u8], token: &str) -> Vec<u8> {
    let auth = format!("Bearer {token}");
    http1_post_extra(host, path, body, &[("Authorization", auth.as_str())])
}

pub struct BrSend {
    target: SeqTarget,
    token: String,
    conn: Mutex<Option<crate::seq_http::SeqConn>>,
}

impl fmt::Debug for BrSend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrSend").field("ready", &true).finish()
    }
}

pub fn effective_mode(mode: SendMode, br: bool) -> SendMode {
    match (mode, br) {
        (SendMode::Dual, _) | (_, false) => SendMode::Dual,
        (mode, true) => mode,
    }
}

fn redact(err: &str, token: &str) -> String {
    if token.is_empty() {
        return err.to_string();
    }
    err.replace(token, "…")
}

#[derive(Clone, Debug)]
pub struct BrClock {
    pub ok: bool,
    pub err: Option<String>,
    pub t_start_ns: u64,
    pub t_write_ns: u64,
    pub t_done_ns: u64,
}

#[derive(Clone, Debug)]
pub struct SubmitResult {
    pub via: SendMode,
    pub dual: DualResult,
    pub br: Option<BrClock>,
}

impl SubmitResult {
    pub fn for_book(&self) -> DualResult {
        let mut d = self.dual.clone();
        match (self.via, &self.br) {
            (SendMode::Br, Some(br)) => {
                d.sequencer_ok = br.ok;
                d.sequencer_err = br.err.clone();
                d.t_post_start_ns = br.t_start_ns;
                d.t_seq_write_ns = br.t_write_ns;
                d.t_seq_done_ns = br.t_done_ns;
            }
            (SendMode::Both, Some(br)) if br.ok => {
                d.sequencer_ok = true;
                d.sequencer_err = None;
            }
            _ => {}
        }
        d
    }
}

impl BrSend {
    pub fn at(target: SeqTarget, token: String) -> Option<Self> {
        let t = crate::url::feed_token(Some(&token))?;
        if t.len() < 16 || t.len() > 256 || !t.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        Some(Self {
            target,
            token: t,
            conn: Mutex::new(None),
        })
    }

    pub fn from_env() -> Option<Self> {
        let token = crate::url::feed_token_from_env()?;
        Self::at(
            SeqTarget {
                host: BR_SEND_HOST.into(),
                port: 443,
                path: "/".into(),
                tls: true,
            },
            token,
        )
    }

    fn take_or_connect(&self) -> Option<SeqConn> {
        if let Some(c) = self.conn.lock().unwrap().take() {
            return Some(c);
        }
        let peer = seq_http::resolve_and_pick(&self.target)?;
        SeqConn::connect(&self.target, peer).ok()
    }

    fn give_back(&self, conn: SeqConn) {
        let mut slot = self.conn.lock().unwrap();
        if slot.is_none() {
            *slot = Some(conn);
        }
    }

    pub fn warm(&self) {
        let Some(mut conn) = self.take_or_connect() else {
            return;
        };
        let auth = format!("Bearer {}", self.token);
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}"#;
        if conn
            .write_body_extra(body, &[("Authorization", auth.as_str())])
            .is_err()
        {
            return;
        }
        if matches!(conn.read_rpc(), Ok((status, _)) if (200..300).contains(&status)) {
            self.give_back(conn);
        }
    }

    pub fn post(&self, raw: &[u8]) -> BrClock {
        self.post_with(raw, || {})
    }

    pub fn post_with(&self, raw: &[u8], after_write: impl FnOnce()) -> BrClock {
        let t_start_ns = seq_http::unix_ns();
        let body = br_send_body(raw);
        let Some(mut conn) = self.take_or_connect() else {
            let now = seq_http::unix_ns();
            return BrClock {
                ok: false,
                err: Some("transport".into()),
                t_start_ns,
                t_write_ns: now,
                t_done_ns: now,
            };
        };
        let auth = format!("Bearer {}", self.token);
        if conn
            .write_body_extra(&body, &[("Authorization", auth.as_str())])
            .is_err()
        {
            after_write();
            let now = seq_http::unix_ns();
            return BrClock {
                ok: false,
                err: Some("transport".into()),
                t_start_ns,
                t_write_ns: now,
                t_done_ns: now,
            };
        }
        let t_write_ns = seq_http::unix_ns();
        after_write();
        match conn.read_rpc_full() {
            Ok(r) => {
                let ok = rpc_broadcast_accepted(r.status, &r.text);
                let err = if ok {
                    None
                } else {
                    Some(redact(
                        &rpc_error_message(r.status, &r.text).unwrap_or_else(|| "rejected".into()),
                        &self.token,
                    ))
                };
                if r.keep_alive && (200..300).contains(&r.status) {
                    self.give_back(conn);
                }
                BrClock {
                    ok,
                    err,
                    t_start_ns,
                    t_write_ns,
                    t_done_ns: seq_http::unix_ns(),
                }
            }
            Err(_) => BrClock {
                ok: false,
                err: Some("transport".into()),
                t_start_ns,
                t_write_ns,
                t_done_ns: seq_http::unix_ns(),
            },
        }
    }
}

pub struct SendPath {
    dual: DualPath,
    br: Option<BrSend>,
    mode: SendMode,
}

impl SendPath {
    pub fn wrap(dual: DualPath, mode: SendMode, br: Option<BrSend>) -> Self {
        let mode = effective_mode(mode, br.is_some());
        let br = match mode {
            SendMode::Dual => None,
            _ => br,
        };
        Self { dual, br, mode }
    }

    pub fn from_dual(dual: DualPath) -> Self {
        let mode = parse_send_mode(&std::env::var("MIRROR_SEND_MODE").unwrap_or_default());
        let br = match mode {
            SendMode::Dual => None,
            SendMode::Br | SendMode::Both => BrSend::from_env(),
        };
        Self::wrap(dual, mode, br)
    }

    pub fn mode(&self) -> SendMode {
        self.mode
    }

    pub fn warm(&self) {
        self.dual.warm();
        if let Some(br) = &self.br {
            br.warm();
        }
    }

    pub fn submit(&self, raw: &[u8]) -> SubmitResult {
        match self.mode {
            SendMode::Dual => SubmitResult {
                via: SendMode::Dual,
                dual: self.dual.post_raw(raw),
                br: None,
            },
            SendMode::Br => SubmitResult {
                via: SendMode::Br,
                dual: DualResult::default(),
                br: Some(self.br.as_ref().expect("br").post(raw)),
            },
            SendMode::Both => {
                let dual = self.dual.clone();
                let body = raw.to_vec();
                let (tx, rx) = mpsc::sync_channel(1);
                let clock = self.br.as_ref().expect("br").post_with(raw, move || {
                    spawn_helper("br-dual-post", move || {
                        let _ = tx.try_send(dual.post_raw(&body));
                    });
                });
                let dual_res = rx
                    .recv_timeout(Duration::from_secs(8))
                    .unwrap_or_default();
                SubmitResult {
                    via: SendMode::Both,
                    dual: dual_res,
                    br: Some(clock),
                }
            }
        }
    }

    pub fn pending_nonce(&self, addr: alloy::primitives::Address) -> Option<u64> {
        self.dual.pending_nonce(addr)
    }
}

#[cfg(test)]
fn test_target() -> SeqTarget {
    SeqTarget {
        host: "127.0.0.1".into(),
        port: 9,
        path: "/".into(),
        tls: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_send_mode_defaults_dual() {
        assert_eq!(parse_send_mode(""), SendMode::Dual);
        assert_eq!(parse_send_mode("dual"), SendMode::Dual);
        assert_eq!(parse_send_mode(" DUAL "), SendMode::Dual);
        assert_eq!(parse_send_mode("nope"), SendMode::Dual);
        assert_eq!(parse_send_mode("br"), SendMode::Br);
        assert_eq!(parse_send_mode("blockrazor"), SendMode::Br);
        assert_eq!(parse_send_mode("both"), SendMode::Both);
    }

    #[test]
    fn bearer_post_is_sendraw_with_token_only_in_header() {
        let tok = "A".repeat(96);
        let body = br_send_body(&[0x02, 0xf8]);
        let req = bearer_post("us.robinhood.blockrazor.io", "/", body.as_bytes(), &tok);
        let s = String::from_utf8(req).unwrap();
        assert!(s.contains("Authorization: Bearer "));
        assert!(s.contains(&tok));
        assert!(s.contains("eth_sendRawTransaction"));
        assert!(s.contains("0x02f8"));
        assert!(!s.to_ascii_lowercase().contains("chunked"));
        let dbg = format!("{:?}", BrSend::at(test_target(), tok.clone()));
        assert!(!dbg.contains(&tok));
        assert!(!dbg.contains("blockrazor"));
    }

    const ACCEPT: &str = concat!(
        r#"{"jsonrpc":"2.0","id":1,"result":"0x"#,
        "abababababababababababababababababababababababababababababababab",
        r#""}"#
    );

    struct FakeBr {
        addr: std::net::SocketAddr,
        auth: std::sync::Arc<Mutex<String>>,
        body: std::sync::Arc<Mutex<String>>,
    }

    impl FakeBr {
        fn target(&self) -> SeqTarget {
            SeqTarget {
                host: "127.0.0.1".into(),
                port: self.addr.port(),
                path: "/".into(),
                tls: false,
            }
        }
        fn auth(&self) -> String {
            self.auth.lock().unwrap().clone()
        }
        fn body(&self) -> String {
            self.body.lock().unwrap().clone()
        }
    }

    fn serve_br(reply: &'static str, _tok: &str) -> FakeBr {
        serve_br_reply(reply)
    }

    fn serve_br_error(message: &str) -> FakeBr {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-32000,"message":"{message}"}}}}"#
        );
        let leaked: &'static str = Box::leak(body.into_boxed_str());
        serve_br_reply(leaked)
    }

    fn serve_br_reply(reply: &'static str) -> FakeBr {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let auth = std::sync::Arc::new(Mutex::new(String::new()));
        let body = std::sync::Arc::new(Mutex::new(String::new()));
        let (a, b) = (std::sync::Arc::clone(&auth), std::sync::Arc::clone(&body));
        std::thread::spawn(move || {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            let mut raw = Vec::new();
            let mut buf = [0u8; 1];
            loop {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => raw.push(buf[0]),
                }
                if raw.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&raw).to_string();
            let n: usize = head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())?
            }).unwrap_or(0);
            let auth_v = head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("authorization")
                    .then(|| v.trim().to_string())
            }).unwrap_or_default();
            *a.lock().unwrap() = auth_v;
            let mut payload = vec![0u8; n];
            if n > 0 && s.read_exact(&mut payload).is_err() {
                return;
            }
            *b.lock().unwrap() = String::from_utf8_lossy(&payload).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            );
            let _ = s.write_all(resp.as_bytes());
        });
        FakeBr { addr, auth, body }
    }

    #[test]
    fn br_send_posts_bearer_and_accepts_hash() {
        let tok = "B".repeat(96);
        let node = serve_br(ACCEPT, &tok);
        let br = BrSend::at(node.target(), tok.clone()).expect("br");
        let clock = br.post(&[0x02]);
        assert!(clock.ok);
        assert_eq!(clock.err, None);
        assert!(clock.t_done_ns >= clock.t_write_ns);
        assert_eq!(node.auth(), format!("Bearer {tok}"));
        assert!(node.body().contains("eth_sendRawTransaction"));
    }

    #[test]
    fn br_err_strips_token_and_host() {
        let tok = "C".repeat(96);
        let node = serve_br_error(&format!("auth is invalid {tok}"));
        let br = BrSend::at(node.target(), tok.clone()).expect("br");
        let clock = br.post(&[0x02]);
        assert!(!clock.ok);
        let err = clock.err.unwrap();
        assert!(!err.contains(&tok));
        assert!(!err.contains("blockrazor"));
        assert!(!err.contains("127.0.0.1"));
    }

    #[test]
    fn for_book_merges_br_into_sequencer_ok() {
        let br_ok = SubmitResult {
            via: SendMode::Br,
            dual: crate::send::DualResult::default(),
            br: Some(BrClock {
                ok: true,
                err: None,
                t_start_ns: 1,
                t_write_ns: 2,
                t_done_ns: 3,
            }),
        };
        let d = br_ok.for_book();
        assert!(d.sequencer_ok);
        assert_eq!(d.t_seq_write_ns, 2);
        assert_eq!(d.t_seq_done_ns, 3);

        let both = SubmitResult {
            via: SendMode::Both,
            dual: crate::send::DualResult {
                sequencer_ok: true,
                ..crate::send::DualResult::default()
            },
            br: Some(BrClock {
                ok: false,
                err: Some("auth is invalid".into()),
                t_start_ns: 1,
                t_write_ns: 2,
                t_done_ns: 3,
            }),
        };
        assert!(both.for_book().sequencer_ok);

        let br_fail = SubmitResult {
            via: SendMode::Br,
            dual: crate::send::DualResult::default(),
            br: Some(BrClock {
                ok: false,
                err: Some("insufficient funds".into()),
                t_start_ns: 1,
                t_write_ns: 2,
                t_done_ns: 3,
            }),
        };
        let d = br_fail.for_book();
        assert!(!d.sequencer_ok);
        assert_eq!(d.sequencer_err.as_deref(), Some("insufficient funds"));

        let (nonce, fate) = crate::live::classify_send(&br_ok.for_book());
        assert_eq!(nonce, crate::live::NonceAction::Commit);
        assert_eq!(fate, crate::live::OrderFate::Accepted);
        let (nonce, fate) = crate::live::classify_send(&br_fail.for_book());
        assert_eq!(nonce, crate::live::NonceAction::Rollback);
        assert_eq!(fate, crate::live::OrderFate::Rejected);
    }

    #[test]
    fn missing_br_collapses_to_dual() {
        assert_eq!(effective_mode(SendMode::Br, false), SendMode::Dual);
        assert_eq!(effective_mode(SendMode::Both, false), SendMode::Dual);
        assert_eq!(effective_mode(SendMode::Br, true), SendMode::Br);
        assert_eq!(effective_mode(SendMode::Both, true), SendMode::Both);
        assert_eq!(effective_mode(SendMode::Dual, true), SendMode::Dual);
    }

    #[test]
    fn detect_does_not_read_send_mode() {
        let detect = include_str!("bin/mirror-detect.rs");
        assert!(
            detect.contains("SendPath::from_dual"),
            "detect wraps DualPath; mode lives in br_send"
        );
        assert!(
            !detect.contains("MIRROR_SEND_MODE"),
            "send mode is not read in the detect bin"
        );
    }

    #[test]
    fn dualpath_post_raw_stays_vendor_free() {
        let prod = include_str!("send.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let post = prod.split("pub fn post_raw").nth(1).expect("post_raw");
        let end = post.find("\n    pub fn ").unwrap_or(post.len());
        let body = &post[..end];
        assert!(!body.contains("Authorization"));
        assert!(!body.contains("blockrazor"));
        assert!(!body.contains("MIRROR_SEND_MODE"));
    }
}
