//! Second block source: the exec RPC raced against the feed, per block number.
//!
//! The relay is the fastest source we have when the feed is healthy (probe
//! 2026-09-04: ~150 ms ahead of the exec head). It stalls for 1–3 s and bursts,
//! and for minutes when upstream drops, while the exec head keeps moving. This
//! module only has to win in those windows: it fetches a block from the exec
//! RPC when the head poller has seen it and the feed has not delivered it. In
//! steady state that is zero extra calls. RPC blocks arrive with `from`
//! resolved, so they cost no ECDSA. The worker dedupes by block number; the
//! first source to deliver a block decides it, the other copy is dropped.
//!
//! Never the sequencer endpoint. Never the fire path's client.

use crate::recover::RecoveredTx;
use alloy::primitives::{Address, Bytes, B256, U256};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Who delivered a frame. Stamped on every decided row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameSource {
    Feed,
    Rpc,
    Direct,
}

impl FrameSource {
    pub fn as_str(self) -> &'static str {
        match self {
            FrameSource::Feed => "feed",
            FrameSource::Rpc => "rpc",
            FrameSource::Direct => "direct",
        }
    }
}

#[cfg(test)]
mod source_tests {
    use super::FrameSource;

    #[test]
    fn direct_as_str() {
        assert_eq!(FrameSource::Direct.as_str(), "direct");
    }
}

/// A block from `eth_getBlockByNumber(n, true)`, already recovered.
#[derive(Debug, Clone)]
pub struct RpcBlock {
    pub number: u64,
    pub timestamp: u64,
    pub txs: Vec<RecoveredTx>,
}

pub fn block_rpc_body(number: u64) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_getBlockByNumber",
        "params": [format!("{number:#x}"), true],
    })
    .to_string()
}

fn hex_u64(v: Option<&serde_json::Value>) -> Option<u64> {
    let s = v?.as_str()?.trim().trim_start_matches("0x");
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 16).ok()
}

fn hex_u256(v: Option<&serde_json::Value>) -> Option<U256> {
    let s = v?.as_str()?.trim();
    U256::from_str_radix(s.trim_start_matches("0x"), 16).ok()
}

fn hex_bytes(v: Option<&serde_json::Value>) -> Option<Bytes> {
    let s = v?.as_str()?.trim().trim_start_matches("0x");
    if s.is_empty() {
        return Some(Bytes::new());
    }
    hex::decode(s).ok().map(Bytes::from)
}

fn hex_address(v: Option<&serde_json::Value>) -> Option<Address> {
    v?.as_str()?.trim().parse().ok()
}

fn hex_b256(v: Option<&serde_json::Value>) -> Option<B256> {
    v?.as_str()?.trim().parse().ok()
}

/// `None` when the node does not have the block yet (`result: null`), on an
/// RPC error, or when the response is not a full-transaction block.
/// Transactions that fail to parse are skipped, never the whole block.
pub fn parse_block_full(text: &str) -> Option<RpcBlock> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return None;
    }
    let obj = v.get("result")?.as_object()?;
    let number = hex_u64(obj.get("number"))?;
    let timestamp = hex_u64(obj.get("timestamp")).unwrap_or(0);
    let list = obj.get("transactions")?.as_array()?;
    let txs = list
        .iter()
        .filter_map(|t| {
            let t = t.as_object()?;
            Some(RecoveredTx {
                tx_hash: hex_b256(t.get("hash"))?,
                from: hex_address(t.get("from"))?,
                to: match t.get("to") {
                    None | Some(serde_json::Value::Null) => None,
                    other => Some(hex_address(other)?),
                },
                value: hex_u256(t.get("value")).unwrap_or(U256::ZERO),
                input: hex_bytes(t.get("input")).unwrap_or_default(),
            })
        })
        .collect();
    Some(RpcBlock {
        number,
        timestamp,
        txs,
    })
}

/// Blocks worth fetching right now: those the exec head has reached that
/// neither the feed (`feed_hi`) nor an earlier fetch (`fetched_hi`) has
/// delivered, at most `cap` deep so a long stall does not turn into a
/// backlog crawl (the feed replays the backlog itself; we only need the
/// freshest blocks now). Ascending.
pub fn plan_fetch(exec_head: u64, feed_hi: u64, fetched_hi: u64, cap: u64) -> Vec<u64> {
    if exec_head == 0 {
        return Vec::new();
    }
    let floor = feed_hi.max(fetched_hi).max(exec_head.saturating_sub(cap));
    (floor + 1..=exec_head).collect()
}

/// First delivery of a block number wins. Remembers the last `window` numbers
/// below the highest admitted so a feed backlog replaying blocks the RPC path
/// already decided is dropped, while genuinely older backlog (below the
/// window) is still admitted and processed as backlog.
pub struct Dedupe {
    hi: u64,
    recent: HashSet<u64>,
    window: u64,
}

impl Dedupe {
    pub fn new(window: u64) -> Self {
        Self {
            hi: 0,
            recent: HashSet::new(),
            window,
        }
    }

    /// `true` when this block has not been admitted before.
    pub fn admit(&mut self, number: u64) -> bool {
        if !self.recent.insert(number) {
            return false;
        }
        if number > self.hi {
            self.hi = number;
            let cut = self.hi.saturating_sub(self.window);
            self.recent.retain(|n| *n >= cut);
        }
        true
    }

    pub fn hi(&self) -> u64 {
        self.hi
    }
}

/// Own connection pool: a slow exec node here must not queue behind, or ahead
/// of, the send thread's DualPath client. Short timeout: a block that takes
/// more than a second to arrive has lost the race anyway.
pub fn client() -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(1500))
        .pool_max_idle_per_host(2)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .tcp_nodelay(true)
        .build()
        .ok()
}

/// The race loop. Every `tick`: read the exec head (from the existing head
/// poller, no extra call), read the newest sequence the feed reader has parsed,
/// fetch the blocks in between (`plan_fetch`) and hand each one to `deliver`
/// as a frame. Returns when `stop` is set; the caller drops the mailbox sender
/// it gave `deliver`, so a dead reader still disconnects the worker.
pub fn run_race<H, D>(
    client: &reqwest::blocking::Client,
    url: &str,
    mut exec_head: H,
    feed_hi: &AtomicU64,
    stop: &AtomicBool,
    cap: u64,
    tick: Duration,
    mut deliver: D,
) where
    H: FnMut() -> u64,
    D: FnMut(crate::feed::FeedFrame),
{
    let mut fetched_hi = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let head = exec_head();
        let feed = feed_hi.load(Ordering::Relaxed);
        for n in plan_fetch(head, feed, fetched_hi, cap) {
            // The feed may have caught up while we were fetching the previous block.
            if feed_hi.load(Ordering::Relaxed) >= n {
                fetched_hi = fetched_hi.max(n);
                continue;
            }
            match fetch_block(client, url, n) {
                Some(block) => {
                    fetched_hi = fetched_hi.max(n);
                    deliver(crate::feed::FeedFrame::from_rpc_block(block));
                }
                // Head poller saw it, this node has not served it yet; retry next tick.
                None => break,
            }
        }
        std::thread::sleep(tick);
    }
}

/// One block from the exec RPC. `None` when the node does not have it yet.
pub fn fetch_block(client: &reqwest::blocking::Client, url: &str, number: u64) -> Option<RpcBlock> {
    let resp = client
        .post(url)
        .header("content-type", "application/json")
        .body(block_rpc_body(number))
        .send()
        .ok()?;
    if !(200..300).contains(&resp.status().as_u16()) {
        return None;
    }
    parse_block_full(&resp.text().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: &str = r#"{"jsonrpc":"2.0","id":1,"result":{
        "number":"0x33e998e","timestamp":"0x6a9b7a37","baseFeePerGas":"0x5f5e100",
        "transactions":[
          {"hash":"0xa034864a70191c305a70477c10dc7e543ccfade5b5d893607088165a9db8439c",
           "from":"0x2a16e2aaa49774d4446b1b5732872cf932396b00",
           "to":"0xe492a6bd6f2ab17e2a9fb8f4a6e4a2cbc77f0a5e",
           "value":"0x2386f26fc10000","input":"0x3593564c0000"},
          {"hash":"0x0000000000000000000000000000000000000000000000000000000000000001",
           "from":"0x0000000000000000000000000000000000000001",
           "to":null,"value":"0x0","input":"0x60806040"},
          {"hash":"not-a-hash","from":"0x02","to":null,"value":"0x0","input":"0x"}
        ]}}"#;

    #[test]
    fn parses_full_block_into_recovered_txs_without_ecdsa() {
        let b = parse_block_full(BLOCK).expect("block");
        assert_eq!(b.number, 54434190);
        assert_eq!(b.timestamp, 0x6a9b7a37);
        assert_eq!(b.txs.len(), 2, "malformed tx is skipped, not the block");
        let t = &b.txs[0];
        assert_eq!(
            format!("{:#x}", t.from),
            "0x2a16e2aaa49774d4446b1b5732872cf932396b00"
        );
        assert_eq!(
            format!("{:#x}", t.to.unwrap()),
            "0xe492a6bd6f2ab17e2a9fb8f4a6e4a2cbc77f0a5e"
        );
        assert_eq!(t.value, U256::from(10_000_000_000_000_000u64));
        assert_eq!(&t.input[..4], &[0x35, 0x93, 0x56, 0x4c]);
        assert!(b.txs[1].to.is_none(), "contract creation keeps to = None");
    }

    #[test]
    fn null_result_and_rpc_error_are_not_blocks() {
        assert!(parse_block_full(r#"{"jsonrpc":"2.0","id":1,"result":null}"#).is_none());
        assert!(parse_block_full(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"x"}}"#
        )
        .is_none());
        assert!(parse_block_full("nope").is_none());
    }

    #[test]
    fn body_asks_for_full_transactions_of_one_block() {
        let b = block_rpc_body(54434398);
        assert!(b.contains("eth_getBlockByNumber"));
        assert!(b.contains("\"0x33e9a5e\""));
        assert!(b.contains(",true]"), "full tx objects, not hashes");
    }

    #[test]
    fn plan_fetches_nothing_while_feed_is_ahead_of_or_level_with_exec_head() {
        assert!(plan_fetch(100, 100, 0, 4).is_empty());
        assert!(
            plan_fetch(100, 103, 0, 4).is_empty(),
            "feed ahead: relay wins"
        );
        assert!(plan_fetch(0, 0, 0, 4).is_empty(), "no head yet");
    }

    #[test]
    fn plan_fetches_only_what_the_feed_has_not_delivered_capped() {
        assert_eq!(plan_fetch(100, 98, 0, 4), vec![99, 100]);
        assert_eq!(plan_fetch(100, 98, 99, 4), vec![100], "already fetched 99");
        assert_eq!(
            plan_fetch(100, 50, 0, 4),
            vec![97, 98, 99, 100],
            "long stall: freshest `cap` blocks only, the feed replays the rest"
        );
        assert_eq!(plan_fetch(100, 50, 100, 4), Vec::<u64>::new());
    }

    #[test]
    fn dedupe_first_delivery_wins_and_backlog_replay_is_dropped() {
        let mut d = Dedupe::new(1024);
        assert!(d.admit(100), "rpc delivered 100 first");
        assert!(d.admit(101));
        assert!(!d.admit(100), "feed replays 100: duplicate");
        assert!(!d.admit(101));
        assert!(d.admit(102), "feed delivers 102 first");
        assert!(!d.admit(102), "rpc copy of 102 is the duplicate");
        assert_eq!(d.hi(), 102);
    }

    #[test]
    fn dedupe_admits_backlog_below_the_window_and_forgets_it() {
        let mut d = Dedupe::new(8);
        assert!(d.admit(1000));
        assert!(d.admit(500), "old backlog on connect is still processed");
        assert!(d.admit(1001));
        assert!(d.admit(500), "below the window it is not remembered");
        assert!(!d.admit(1000), "inside the window it is");
    }

    /// Serves `eth_getBlockByNumber` for any number with one tx; `null` above `avail`.
    fn serve_blocks(avail: u64) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let num = req
                    .split("\"params\":[\"0x")
                    .nth(1)
                    .and_then(|r| r.split('"').next())
                    .and_then(|h| u64::from_str_radix(h, 16).ok())
                    .unwrap_or(0);
                let result = if num <= avail {
                    format!(
                        r#"{{"number":"{num:#x}","timestamp":"0x10","transactions":[{{"hash":"0x{:064x}","from":"0x2a16e2aaa49774d4446b1b5732872cf932396b00","to":"0xe492a6bd6f2ab17e2a9fb8f4a6e4a2cbc77f0a5e","value":"0x0","input":"0x"}}]}}"#,
                        num
                    )
                } else {
                    "null".to_string()
                };
                let body = format!(r#"{{"jsonrpc":"2.0","id":1,"result":{result}}}"#);
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
        });
        format!("http://{addr}/")
    }

    #[test]
    fn race_delivers_only_blocks_the_feed_has_not_shown_and_stops() {
        let url = serve_blocks(100);
        let client = client().unwrap();
        let feed_hi = AtomicU64::new(98);
        let stop = AtomicBool::new(false);
        let mut got: Vec<(u64, FrameSource, usize)> = Vec::new();
        let mut ticks = 0;
        run_race(
            &client,
            &url,
            || {
                ticks += 1;
                if ticks >= 3 {
                    stop.store(true, Ordering::Relaxed);
                }
                100
            },
            &feed_hi,
            &stop,
            4,
            Duration::from_millis(1),
            |f| {
                got.push((
                    f.sequence,
                    f.source,
                    f.recovered.as_ref().map_or(0, |r| r.len()),
                ))
            },
        );
        assert_eq!(
            got,
            vec![(99, FrameSource::Rpc, 1), (100, FrameSource::Rpc, 1)],
            "99 and 100 once each, never re-fetched on later ticks"
        );
    }

    #[test]
    fn race_waits_when_the_node_has_not_served_the_head_yet() {
        let url = serve_blocks(99);
        let client = client().unwrap();
        let feed_hi = AtomicU64::new(98);
        let stop = AtomicBool::new(false);
        let mut got = Vec::new();
        let mut ticks = 0;
        run_race(
            &client,
            &url,
            || {
                ticks += 1;
                if ticks >= 2 {
                    stop.store(true, Ordering::Relaxed);
                }
                100
            },
            &feed_hi,
            &stop,
            4,
            Duration::from_millis(1),
            |f| got.push(f.sequence),
        );
        assert_eq!(
            got,
            vec![99],
            "100 is null on this node: retried next tick, not skipped"
        );
    }

    #[test]
    fn rpc_frame_needs_no_recovery_and_shares_the_sequence_space() {
        let b = parse_block_full(BLOCK).unwrap();
        let f = crate::feed::FeedFrame::from_rpc_block(b);
        assert_eq!(f.sequence, 54434190);
        assert_eq!(f.block_number, Some(54434190));
        assert!(f.payloads.is_empty());
        assert_eq!(f.tx_count(), 2);
        assert_eq!(f.source, FrameSource::Rpc);
    }

    #[test]
    fn race_client_is_its_own_pool_with_a_short_timeout() {
        let src = include_str!("blocks.rs");
        let body = src.split("pub fn client()").nth(1).expect("client");
        let body = body.split("pub fn fetch_block").next().unwrap_or(body);
        assert!(
            body.contains("Client::builder()"),
            "own client, never DualPath's"
        );
        assert!(body.contains("from_millis(1500)"));
        assert!(body.contains("tcp_nodelay(true)"));
        assert!(
            !src.contains(concat!("MIRROR_", "SEQUENCER_HTTP")),
            "blocks come from exec only, never the sequencer"
        );
    }
}
