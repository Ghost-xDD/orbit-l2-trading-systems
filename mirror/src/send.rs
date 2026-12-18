use crate::affinity::spawn_helper;
use crate::reconcile::parse_eth_call_u256;
use crate::seq_http::{self, SeqConn, SeqTarget};
use crate::types::{USDG, WETH};
use alloy::primitives::{Address, B256, U256};
use std::fs;
use std::io::{self, Cursor, Read};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
pub struct DualPath {
    exec: String,
    seq_target: SeqTarget,
    client: reqwest::blocking::Client,
    seq: Arc<Mutex<SeqPool>>,
    /// How many NLB nodes receive each raw tx (1 = no hedge). `MIRROR_SEQUENCER_HEDGE`.
    hedge: usize,
}

/// Sequencer sockets. One in-flight request per socket (HTTP/1.1, no pipelining),
/// so a fire never queues behind an exit sell that is still waiting on its reply.
struct SeqPool {
    /// NLB nodes ranked best-first at the last `warm()`; a pin is always first.
    ranked: Vec<SocketAddr>,
    /// Warm keep-alive sockets not currently carrying a request.
    idle: Vec<SeqConn>,
    /// Ranking was injected (tests); `warm()` must not replace it from DNS.
    fixed: bool,
}

/// Default fan-out: best node + one hedge. Same nonce, so the sequencer can only
/// include one copy; the duplicate comes back as a JSON-RPC error we expect.
const HEDGE_DEFAULT: usize = 2;
const HEDGE_MAX: usize = 3;
/// Idle sockets kept per hedged node: one for the send thread, one for an exit
/// sell that may be in flight at the same time.
const IDLE_PER_PEER: usize = 2;
/// After the primary replied OK, how long we wait for the hedge reply (for the
/// tape only). Both replies come back after the same block seal, so this is
/// slack for jitter, not a second round trip.
const HEDGE_JOIN_OK: Duration = Duration::from_millis(25);
/// When the primary failed, the hedge is our only chance: wait for it properly.
const HEDGE_JOIN_FAIL: Duration = Duration::from_secs(8);

fn hedge_from_env() -> usize {
    std::env::var("MIRROR_SEQUENCER_HEDGE")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, HEDGE_MAX))
        .unwrap_or(HEDGE_DEFAULT)
}

fn shared_client() -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .pool_max_idle_per_host(4)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .tcp_nodelay(true)
        .build()
        .ok()
}

#[derive(Clone, Debug, Default)]
pub struct DualResult {
    pub exec_ok: bool,
    pub sequencer_ok: bool,
    pub t_post_start_ns: u64,
    pub t_seq_write_ns: u64,
    pub t_seq_done_ns: u64,
    pub t_exec_write_ns: u64,
    pub t_exec_done_ns: u64,
    pub exec_err: Option<String>,
    pub sequencer_err: Option<String>,
    /// Sequencer TCP peer IP (NLB node) that took the primary write. Never a URL.
    pub seq_peer: Option<String>,
    /// Second NLB node that received the same raw tx, when hedged.
    pub seq_hedge_peer: Option<String>,
    /// Hedge reply: `Some(true)` accepted, `Some(false)` rejected (expected when the
    /// primary won: same nonce), `None` when not hedged or the reply had not
    /// arrived within the join window.
    pub seq_hedge_ok: Option<bool>,
}

pub struct HeadCache {
    exec: AtomicU64,
    sequencer: AtomicU64,
}

impl HeadCache {
    pub fn new() -> Self {
        Self {
            exec: AtomicU64::new(0),
            sequencer: AtomicU64::new(0),
        }
    }

    pub fn store(&self, exec: Option<u64>, sequencer: Option<u64>) {
        if let Some(v) = exec {
            self.exec.store(v, Ordering::Relaxed);
        }
        if let Some(v) = sequencer {
            self.sequencer.store(v, Ordering::Relaxed);
        }
    }

    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.exec.load(Ordering::Relaxed),
            self.sequencer.load(Ordering::Relaxed),
        )
    }
}

struct PathClock {
    ok: bool,
    write_ns: u64,
    done_ns: u64,
    err: Option<String>,
}

struct StampRead {
    data: Cursor<Vec<u8>>,
    write_ns: Arc<AtomicU64>,
    wrote: Option<SyncSender<()>>,
}

impl Read for StampRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.data.read(buf)?;
        if self.data.position() as usize >= self.data.get_ref().len() {
            self.write_ns.store(unix_ns(), Ordering::Relaxed);
            if let Some(tx) = self.wrote.take() {
                let _ = tx.try_send(());
            }
        }
        Ok(n)
    }
}

pub trait Broadcaster {
    fn post_raw(&self, raw: &[u8]) -> DualResult;
}

impl Broadcaster for DualPath {
    fn post_raw(&self, raw: &[u8]) -> DualResult {
        DualPath::post_raw(self, raw)
    }
}

impl DualPath {
    pub fn from_env() -> Option<Self> {
        let exec = std::env::var("MIRROR_EXEC_RPC")
            .ok()
            .filter(|s| !s.is_empty())?;
        let sequencer = std::env::var("MIRROR_SEQUENCER_HTTP")
            .ok()
            .filter(|s| !s.is_empty())?;
        Self::from_urls(exec, sequencer)
    }

    fn from_urls(exec: String, sequencer: String) -> Option<Self> {
        Self::from_urls_hedged(exec, sequencer, hedge_from_env())
    }

    fn from_urls_hedged(exec: String, sequencer: String, hedge: usize) -> Option<Self> {
        let seq_target = seq_http::parse_seq_url(&sequencer)?;
        Some(Self {
            exec,
            seq_target,
            client: shared_client()?,
            seq: Arc::new(Mutex::new(SeqPool {
                ranked: Vec::new(),
                idle: Vec::new(),
                fixed: false,
            })),
            hedge: hedge.clamp(1, HEDGE_MAX),
        })
    }

    /// Nodes that receive each raw tx: the first `hedge` of the ranking.
    fn hedged_peers(&self, pool: &SeqPool) -> Vec<SocketAddr> {
        pool.ranked.iter().take(self.hedge).copied().collect()
    }

    /// Idle-warm every socket. Sequencer work stays on the send thread (never a
    /// sidecar). Re-ranks the NLB nodes by RTT (pin first) off-lock, then makes sure
    /// one pinged keep-alive socket exists per hedged node. Dead or surplus sockets
    /// are dropped here, never on the fire path.
    pub fn warm(&self) {
        let exec = self.exec.clone();
        let client = self.client.clone();
        let exec_handle = spawn_helper("seq-exec-ping", move || {
            ping_one(&client, &exec);
        });
        let fixed = self.seq.lock().unwrap().fixed;
        let ranked = if fixed {
            Vec::new()
        } else {
            seq_http::resolve_ranked(&self.seq_target)
        };
        let (want, mut idle) = {
            let mut pool = self.seq.lock().unwrap();
            if !ranked.is_empty() {
                pool.ranked = ranked;
            }
            (self.hedged_peers(&pool), std::mem::take(&mut pool.idle))
        };
        idle.retain_mut(|c| want.contains(&c.peer) && c.ping());
        for peer in &want {
            if !idle.iter().any(|c| c.peer == *peer) {
                if let Ok(mut c) = SeqConn::connect(&self.seq_target, *peer) {
                    if c.ping() {
                        idle.push(c);
                    }
                }
            }
        }
        {
            let mut pool = self.seq.lock().unwrap();
            pool.idle.append(&mut idle);
            cap_idle(&mut pool.idle, &want);
        }
        let _ = exec_handle.join();
    }

    /// One idle socket per hedged node, best node first. Only the primary is
    /// connected on demand (it is the fire); a missing hedge socket is skipped and
    /// `warm()` replaces it, so the hedge can never delay the primary write.
    fn take_conns(&self) -> Vec<Option<SeqConn>> {
        let (peers, mut out) = {
            let mut pool = self.seq.lock().unwrap();
            if pool.ranked.is_empty() {
                pool.ranked = seq_http::resolve_ranked(&self.seq_target);
            }
            let peers = self.hedged_peers(&pool);
            let out: Vec<Option<SeqConn>> = peers
                .iter()
                .map(|peer| {
                    pool.idle
                        .iter()
                        .position(|c| c.peer == *peer)
                        .map(|i| pool.idle.swap_remove(i))
                })
                .collect();
            (peers, out)
        };
        if out.is_empty() {
            return out;
        }
        if out[0].is_none() {
            out[0] = SeqConn::connect(&self.seq_target, peers[0]).ok();
        }
        out
    }

    fn give_back(&self, conn: SeqConn) {
        let mut pool = self.seq.lock().unwrap();
        let want = self.hedged_peers(&pool);
        pool.idle.push(conn);
        cap_idle(&mut pool.idle, &want);
    }

    /// Primary write. A write that fails outright (RST already seen) gets one
    /// fresh socket to the same node; anything else is a lost fire.
    fn write_or_reconnect(&self, mut p: SeqConn, body: &str) -> Option<SeqConn> {
        if p.write_body(body).is_ok() {
            return Some(p);
        }
        let peer = p.peer;
        drop(p);
        let mut fresh = SeqConn::connect(&self.seq_target, peer).ok()?;
        fresh.write_body(body).ok()?;
        Some(fresh)
    }

    pub fn poll_heads(&self) -> (Option<u64>, Option<u64>) {
        match latest_block_one(&self.client, &self.exec) {
            Some((num, base_fee)) => {
                if let Some(fee) = base_fee.filter(|f| *f > 0) {
                    crate::sign::set_base_fee_wei(fee);
                }
                (Some(num), None)
            }
            None => (None, None),
        }
    }

    /// Receipt on exec only. Never the sequencer.
    pub fn get_receipt(&self, hash: B256) -> Option<String> {
        rpc_exec_text(&self.client, &self.exec, &receipt_rpc_body(hash))
    }

    pub fn exec_rpc(&self, body: &str) -> Option<String> {
        rpc_exec_text(&self.client, &self.exec, body)
    }

    /// Raw `eth_call` body (`mark::eth_call_rpc_body`) on exec only. Sidecar
    /// mark for Lane A arms; off the fire path.
    pub fn eth_call_text(&self, body: &str) -> Option<String> {
        rpc_exec_text(&self.client, &self.exec, body)
    }

    pub fn balance_of(&self, token: Address, owner: Address) -> Option<U256> {
        let text = rpc_exec_text(&self.client, &self.exec, &balance_of_rpc_body(token, owner))?;
        parse_eth_call_u256(&text)
    }

    /// Balance at exactly `block`. `None` if the replica does not have it yet.
    /// The sidecar's ghost / catch-up sweep reads only this way: a balance is
    /// evidence only at a height that includes every receipt we applied.
    pub fn balance_of_at(&self, token: Address, owner: Address, block: u64) -> Option<U256> {
        let tag = format!("{block:#x}");
        let text = rpc_exec_text(
            &self.client,
            &self.exec,
            &balance_of_rpc_body_at(token, owner, &tag),
        )?;
        parse_eth_call_u256(&text)
    }

    /// Executor slots 2, 7, and `0x15`, then `balanceOf` of slot 2. `None` is boot
    /// (`"latest"`). `Some(n)` is the arm's block. Never logs the exec URL.
    pub fn ff49_words(&self, block: Option<u64>) -> Option<crate::ff49::BootWords> {
        let tag = match block {
            None => "latest".to_string(),
            Some(n) => format!("0x{n:x}"),
        };
        let storage = rpc_exec_text(&self.client, &self.exec, &ff49_storage_batch(&tag))?;
        let slots = batch_results(&storage, 3)?;
        let slot2_hex = slots[0].get("result")?.as_str()?;
        let slot2 = address_from_storage_word(slot2_hex)?;
        let balance = rpc_exec_text(
            &self.client,
            &self.exec,
            &balance_of_rpc_body_at(slot2, crate::ff49::EXEC, &tag),
        )?;
        let bal: serde_json::Value = serde_json::from_str(&balance).ok()?;
        if matches!(bal.get("error"), Some(e) if !e.is_null()) {
            return None;
        }
        let body = serde_json::json!([slots[0], slots[1], slots[2], bal]).to_string();
        crate::ff49::parse_boot_body(&body)
    }

    /// Exec `latest` only. Never the sequencer. Exit-sidecar / idle snapshot, never fire.
    pub fn native_balance(&self, addr: Address) -> Option<U256> {
        let text = rpc_exec_text(&self.client, &self.exec, &native_balance_rpc_body(addr))?;
        parse_eth_call_u256(&text)
    }

    /// Exit-sidecar / idle snapshot, never the fire path.
    /// `on_eoa` reads ETH, WETH, and USDG on the fire EOA. Otherwise WETH, USDG, and the
    /// second ETH read stay on the live swapper.
    pub fn snapshot_funding(
        &self,
        eoa: Address,
        swapper: Address,
        on_eoa: bool,
    ) -> Option<FundingSnapshot> {
        let float = crate::delegate::float_accounts(on_eoa, eoa, swapper);
        let eoa_wei = self.native_balance(eoa)?;
        let swapper_wei = if on_eoa {
            eoa_wei
        } else {
            self.native_balance(float.eth)?
        };
        let snap = FundingSnapshot {
            ts: unix_secs(),
            eoa,
            swapper,
            eoa_wei,
            swapper_wei,
            usdg: self.balance_of(USDG, float.usdg)?,
            weth: self.balance_of(WETH, float.weth)?,
        };
        crate::sign::set_eoa_wei(snap.eoa_wei);
        Some(snap)
    }

    /// Exec only. Never the sequencer. Used at boot, never on the fire path.
    pub fn pending_nonce(&self, addr: Address) -> Option<u64> {
        let text = rpc_exec_text(&self.client, &self.exec, &nonce_rpc_body(addr))?;
        parse_hex_u64_result(&text)
    }

    /// Exec `latest` code. Boot only: a failed read stays on the live swapper.
    pub fn code_at(&self, addr: Address) -> Option<Vec<u8>> {
        let text = rpc_exec_text(&self.client, &self.exec, &code_rpc_body(addr))?;
        parse_eth_code(&text)
    }

    /// Exec `latest` (mined) nonce. A posted tx whose nonce is below this and
    /// has no receipt was superseded: it can never land. Sidecar only.
    pub fn latest_nonce(&self, addr: Address) -> Option<u64> {
        let text = rpc_exec_text(&self.client, &self.exec, &latest_nonce_rpc_body(addr))?;
        parse_hex_u64_result(&text)
    }

    /// Fire path. Order on the wire: primary write, exec POST spawned, hedge write,
    /// then both replies. Nothing between the hand-off and the primary write except
    /// taking a warm socket out of the pool (one short lock).
    pub fn post_raw(&self, raw: &[u8]) -> DualResult {
        let body = raw_to_rpc_body(raw);
        let t_post_start_ns = unix_ns();
        let mut seq = PathClock {
            ok: false,
            write_ns: 0,
            done_ns: 0,
            err: Some("transport".into()),
        };
        let mut seq_peer = None;
        let mut seq_hedge_peer = None;
        let mut seq_hedge_ok = None;
        let exec = self.exec.clone();
        let client = self.client.clone();
        let body_exec = body.clone();
        let mut spawned_exec = false;

        let mut conns = self.take_conns();
        let primary = conns
            .first_mut()
            .and_then(|c| c.take())
            .and_then(|p| self.write_or_reconnect(p, &body));

        if let Some(mut p) = primary {
            seq.write_ns = unix_ns();
            seq_peer = Some(p.peer.ip().to_string());
            {
                let exec = exec.clone();
                let client = client.clone();
                let body_exec = body_exec.clone();
                spawn_helper("seq-exec-post", move || {
                    post_one(&client, &exec, &body_exec);
                });
                spawned_exec = true;
            }
            // Hedge: same bytes to the other node(s); replies read off-thread.
            let mut hedge_rx = Vec::new();
            for slot in conns.iter_mut().skip(1) {
                let Some(mut h) = slot.take() else {
                    continue;
                };
                if h.write_body(&body).is_err() {
                    continue;
                }
                if seq_hedge_peer.is_none() {
                    seq_hedge_peer = Some(h.peer.ip().to_string());
                }
                let (tx, rx) = mpsc::sync_channel::<PathClock>(1);
                let me = self.clone();
                spawn_helper("seq-hedge-read", move || {
                    let reply = read_reply(&mut h);
                    if reply.reusable {
                        me.give_back(h);
                    }
                    let _ = tx.try_send(reply.clock);
                });
                hedge_rx.push(rx);
            }

            let mut reply = read_reply(&mut p);
            if reply.stale {
                // The idle socket had died server-side: the bytes never reached the
                // sequencer. eth_sendRawTransaction is idempotent (same nonce), so
                // resend once on a fresh socket while the hedge is already in flight.
                let peer = p.peer;
                drop(p);
                if let Ok(mut fresh) = SeqConn::connect(&self.seq_target, peer) {
                    if fresh.write_body(&body).is_ok() {
                        seq.write_ns = unix_ns();
                        reply = read_reply(&mut fresh);
                        if reply.reusable {
                            self.give_back(fresh);
                        }
                    }
                }
            } else if reply.reusable {
                self.give_back(p);
            }
            seq.ok = reply.clock.ok;
            seq.done_ns = reply.clock.done_ns;
            seq.err = reply.clock.err;

            let wait = if seq.ok {
                HEDGE_JOIN_OK
            } else {
                HEDGE_JOIN_FAIL
            };
            let deadline = std::time::Instant::now() + wait;
            for rx in hedge_rx {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let Ok(h) = rx.recv_timeout(left) else {
                    continue;
                };
                seq_hedge_ok = Some(seq_hedge_ok.unwrap_or(false) || h.ok);
                if h.ok && (!seq.ok || h.done_ns < seq.done_ns) {
                    seq.ok = true;
                    seq.done_ns = h.done_ns;
                    seq.err = None;
                }
            }
        } else {
            seq.write_ns = unix_ns();
            seq.done_ns = unix_ns();
        }

        if !spawned_exec {
            spawn_helper("seq-exec-post", move || {
                post_one(&client, &exec, &body_exec);
            });
        }
        DualResult {
            exec_ok: false,
            sequencer_ok: seq.ok,
            t_post_start_ns,
            t_seq_write_ns: seq.write_ns,
            t_seq_done_ns: seq.done_ns,
            t_exec_write_ns: 0,
            t_exec_done_ns: 0,
            exec_err: None,
            sequencer_err: seq.err,
            seq_peer,
            seq_hedge_peer,
            seq_hedge_ok,
        }
    }
}

/// Keep at most `IDLE_PER_PEER` idle sockets per hedged node and none for nodes
/// that fell out of the ranking. Oldest first, so a fresh socket survives.
fn cap_idle(idle: &mut Vec<SeqConn>, want: &[SocketAddr]) {
    let mut kept: Vec<SeqConn> = Vec::with_capacity(idle.len());
    for c in idle.drain(..).rev() {
        let same = kept.iter().filter(|k| k.peer == c.peer).count();
        if want.contains(&c.peer) && same < IDLE_PER_PEER {
            kept.push(c);
        }
    }
    kept.reverse();
    *idle = kept;
}

struct Reply {
    clock: PathClock,
    /// Socket can go back to the pool: a 2xx read to the end, keep-alive. A
    /// JSON-RPC error inside a 2xx (the hedge losing on nonce) leaves the socket
    /// perfectly healthy.
    reusable: bool,
    /// The peer closed before sending a byte: an idle socket that died server-side.
    /// The request was never processed, so a resend is safe.
    stale: bool,
}

fn read_reply(conn: &mut SeqConn) -> Reply {
    match conn.read_rpc_full() {
        Ok(r) => {
            let ok = rpc_broadcast_accepted(r.status, &r.text);
            let done_ns = unix_ns();
            let err = if ok {
                None
            } else {
                rpc_error_message(r.status, &r.text).or_else(|| Some("rejected".into()))
            };
            Reply {
                clock: PathClock {
                    ok,
                    write_ns: 0,
                    done_ns,
                    err,
                },
                reusable: r.keep_alive && (200..300).contains(&r.status),
                stale: false,
            }
        }
        Err(e) => Reply {
            clock: PathClock {
                ok: false,
                write_ns: 0,
                done_ns: unix_ns(),
                err: Some("transport".into()),
            },
            reusable: false,
            stale: matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionAborted
            ),
        },
    }
}

fn unix_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FundingSnapshot {
    pub ts: u64,
    pub eoa: Address,
    pub swapper: Address,
    pub eoa_wei: U256,
    pub swapper_wei: U256,
    pub usdg: U256,
    pub weth: U256,
}

impl FundingSnapshot {
    /// One float, two forms: the swapper's WETH plus its native ETH.
    pub fn weth_total(&self) -> U256 {
        self.weth.saturating_add(self.swapper_wei)
    }
}

/// Atomic sibling of `book.json`. Dash reads this; it never calls exec.
pub fn write_funding_snapshot(path: &Path, snap: &FundingSnapshot) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("balances.json")
    ));
    let body = serde_json::json!({
        "ts": snap.ts,
        "eoa": format!("{:#x}", snap.eoa),
        "swapper": format!("{:#x}", snap.swapper),
        "eoa_eth": snap.eoa_wei.to_string(),
        "swapper_eth": snap.swapper_wei.to_string(),
        "usdg": snap.usdg.to_string(),
        "weth": snap.weth.to_string(),
        "weth_total": snap.weth_total().to_string(),
        "source": "exec",
    });
    fs::write(&tmp, body.to_string())?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn ff49_storage_batch(tag: &str) -> String {
    let exec = format!("{:#x}", crate::ff49::EXEC);
    let call = |id: u64, slot: &str| {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "eth_getStorageAt",
            "params": [exec.clone(), slot, tag],
        })
    };
    serde_json::json!([call(0, "0x2"), call(1, "0x7"), call(2, "0x15")]).to_string()
}

fn batch_results(body: &str, n: usize) -> Option<Vec<serde_json::Value>> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let mut arr = v.as_array()?.clone();
    if arr.len() != n {
        return None;
    }
    arr.sort_by_key(|item| item.get("id").and_then(|id| id.as_u64()).unwrap_or(u64::MAX));
    if arr
        .iter()
        .any(|item| matches!(item.get("error"), Some(e) if !e.is_null()))
    {
        return None;
    }
    if arr
        .iter()
        .any(|item| item.get("result").and_then(|r| r.as_str()).is_none())
    {
        return None;
    }
    Some(arr)
}

fn address_from_storage_word(hex: &str) -> Option<Address> {
    let word = U256::from_str_radix(hex.trim_start_matches("0x"), 16).ok()?;
    let be = word.to_be_bytes::<32>();
    let mut addr = [0u8; 20];
    addr.copy_from_slice(&be[12..]);
    Some(Address::from(addr))
}

fn rpc_exec_text(client: &reqwest::blocking::Client, url: &str, body: &str) -> Option<String> {
    let resp = client
        .post(url)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .ok()?;
    if !(200..300).contains(&resp.status().as_u16()) {
        return None;
    }
    resp.text().ok()
}

fn receipt_rpc_body(hash: B256) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_getTransactionReceipt",
        "params": [format!("{hash:#x}")],
    })
    .to_string()
}

pub fn eth_call_body(from: Address, to: Address, data: &[u8]) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_call",
        "params": [{
            "from": format!("{from:#x}"),
            "to": format!("{to:#x}"),
            "data": format!("0x{}", hex::encode(data)),
        }, "latest"],
    })
    .to_string()
}

fn balance_of_rpc_body(token: Address, owner: Address) -> String {
    balance_of_rpc_body_at(token, owner, "latest")
}

/// `eth_call balanceOf` pinned to a block tag. A replica that has not reached
/// that block answers with an error, which `parse_eth_call_u256` turns into
/// `None`: no number, no decision.
fn balance_of_rpc_body_at(token: Address, owner: Address, tag: &str) -> String {
    let mut data = vec![0x70, 0xa0, 0x82, 0x31];
    data.extend_from_slice(&[0u8; 12]);
    data.extend_from_slice(owner.as_slice());
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_call",
        "params": [
            {
                "to": format!("{token:#x}"),
                "data": format!("0x{}", hex::encode(data)),
            },
            tag
        ],
    })
    .to_string()
}

fn native_balance_rpc_body(addr: Address) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_getBalance",
        "params": [format!("{addr:#x}"), "latest"],
    })
    .to_string()
}

fn nonce_rpc_body(addr: Address) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_getTransactionCount",
        "params": [format!("{addr:#x}"), "pending"],
    })
    .to_string()
}

fn code_rpc_body(addr: Address) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_getCode",
        "params": [format!("{addr:#x}"), "latest"],
    })
    .to_string()
}

fn parse_eth_code(text: &str) -> Option<Vec<u8>> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return None;
    }
    let hex = v.get("result")?.as_str()?;
    let raw = hex.strip_prefix("0x").unwrap_or(hex);
    if raw.is_empty() {
        return Some(Vec::new());
    }
    hex::decode(raw).ok()
}

fn latest_nonce_rpc_body(addr: Address) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_getTransactionCount",
        "params": [format!("{addr:#x}"), "latest"],
    })
    .to_string()
}

fn parse_hex_u64_result(text: &str) -> Option<u64> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let s = v.get("result")?.as_str()?;
    let hex = s.trim().trim_start_matches("0x");
    u64::from_str_radix(hex, 16).ok()
}

fn raw_to_rpc_body(raw: &[u8]) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_sendRawTransaction",
        "params": [format!("0x{}", hex::encode(raw))],
    })
    .to_string()
}

fn ping_one(client: &reqwest::blocking::Client, url: &str) {
    let _ = client
        .post(url)
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}"#)
        .send();
}

fn post_one(client: &reqwest::blocking::Client, url: &str, body: &str) -> PathClock {
    post_one_notify(client, url, body, None)
}

fn post_one_notify(
    client: &reqwest::blocking::Client,
    url: &str,
    body: &str,
    wrote: Option<SyncSender<()>>,
) -> PathClock {
    let write_ns = Arc::new(AtomicU64::new(0));
    let reader = StampRead {
        data: Cursor::new(body.as_bytes().to_vec()),
        write_ns: Arc::clone(&write_ns),
        wrote: wrote.clone(),
    };
    let resp = match client
        .post(url)
        .header("content-type", "application/json")
        .body(reqwest::blocking::Body::new(reader))
        .send()
    {
        Ok(resp) => resp,
        Err(_) => {
            if let Some(tx) = wrote {
                let _ = tx.try_send(());
            }
            return PathClock {
                ok: false,
                write_ns: write_ns.load(Ordering::Relaxed),
                done_ns: unix_ns(),
                err: Some("transport".into()),
            };
        }
    };
    let status = resp.status().as_u16();
    let text = match resp.text() {
        Ok(text) => text,
        Err(_) => {
            return PathClock {
                ok: false,
                write_ns: write_ns.load(Ordering::Relaxed),
                done_ns: unix_ns(),
                err: Some("transport".into()),
            };
        }
    };
    let ok = rpc_broadcast_accepted(status, &text);
    PathClock {
        ok,
        write_ns: write_ns.load(Ordering::Relaxed),
        done_ns: unix_ns(),
        err: if ok {
            None
        } else {
            rpc_error_message(status, &text).or_else(|| Some("rejected".into()))
        },
    }
}

pub(crate) fn rpc_error_message(status: u16, body: &str) -> Option<String> {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(e) = v.get("error") {
            if !e.is_null() {
                let raw = e
                    .get("message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| e.to_string());
                return Some(truncate_err(&raw));
            }
        }
    }
    if !(200..300).contains(&status) {
        return Some(format!("http {status}"));
    }
    None
}

fn truncate_err(s: &str) -> String {
    const MAX: usize = 160;
    if s.chars().count() <= MAX {
        s.to_string()
    } else {
        s.chars().take(MAX).collect()
    }
}

fn latest_block_one(client: &reqwest::blocking::Client, url: &str) -> Option<(u64, Option<u128>)> {
    let resp = client
        .post(url)
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"eth_getBlockByNumber","params":["latest", false]}"#)
        .send()
        .ok()?;
    if !(200..300).contains(&resp.status().as_u16()) {
        return None;
    }
    parse_latest_block(&resp.text().ok()?)
}

fn parse_hex_u128_str(s: &str) -> Option<u128> {
    let s = s.trim().trim_start_matches("0x");
    u128::from_str_radix(s, 16).ok()
}

fn parse_latest_block(text: &str) -> Option<(u64, Option<u128>)> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return None;
    }
    let result = v.get("result")?;
    let obj = result.as_object()?;
    let number = obj.get("number")?.as_str().and_then(|s| {
        let s = s.trim().trim_start_matches("0x");
        u64::from_str_radix(s, 16).ok()
    })?;
    let base_fee = obj
        .get("baseFeePerGas")
        .and_then(|b| b.as_str())
        .and_then(parse_hex_u128_str);
    Some((number, base_fee))
}

/// HTTP 2xx plus a 32-byte `result` hash, and no JSON-RPC `error`.
/// Transport-ok with a node reject must not count as accepted.
pub(crate) fn rpc_broadcast_accepted(status: u16, body: &str) -> bool {
    if !(200..300).contains(&status) {
        return false;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return false;
    }
    match v.get("result").and_then(|r| r.as_str()) {
        Some(s) if s.starts_with("0x") && s.len() == 66 => {
            s.bytes().skip(2).all(|b| b.is_ascii_hexdigit())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_to_rpc_body_hex_is_identical_for_both_paths() {
        let raw = [0x02u8, 0xde, 0xad, 0xbe, 0xef];
        let exec_body = raw_to_rpc_body(&raw);
        let sequencer_body = raw_to_rpc_body(&raw);
        assert_eq!(exec_body, sequencer_body);
        let v: serde_json::Value = serde_json::from_str(&exec_body).expect("json body");
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["method"], "eth_sendRawTransaction");
        assert_eq!(v["params"][0], "0x02deadbeef");
    }

    #[test]
    fn from_env_returns_none_when_vars_unset() {
        let exec = std::env::var("MIRROR_EXEC_RPC").ok();
        let sequencer = std::env::var("MIRROR_SEQUENCER_HTTP").ok();
        // SAFETY: this test is the only code that mutates these keys, and it
        // restores them before returning.
        unsafe {
            std::env::remove_var("MIRROR_EXEC_RPC");
            std::env::remove_var("MIRROR_SEQUENCER_HTTP");
        }
        let got = DualPath::from_env();
        unsafe {
            match exec {
                Some(v) => std::env::set_var("MIRROR_EXEC_RPC", v),
                None => std::env::remove_var("MIRROR_EXEC_RPC"),
            }
            match sequencer {
                Some(v) => std::env::set_var("MIRROR_SEQUENCER_HTTP", v),
                None => std::env::remove_var("MIRROR_SEQUENCER_HTTP"),
            }
        }
        assert!(got.is_none());
    }

    #[test]
    fn detect_and_fire_do_not_reference_send_module() {
        assert!(!include_str!("fire.rs").contains("crate::send"));
        assert!(!include_str!("detect.rs").contains("crate::send"));
    }

    #[test]
    fn rpc_accepts_only_a_tx_hash_result() {
        let hash = format!("\"0x{}\"", "ab".repeat(32));
        assert!(rpc_broadcast_accepted(
            200,
            &format!(r#"{{"jsonrpc":"2.0","id":1,"result":{hash}}}"#)
        ));
    }

    #[test]
    fn rpc_rejects_json_error_even_on_http_200() {
        assert!(!rpc_broadcast_accepted(
            200,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"nonce too low"}}"#
        ));
    }

    #[test]
    fn rpc_rejects_http_failure_even_with_a_hash_body() {
        let hash = format!("\"0x{}\"", "cd".repeat(32));
        assert!(!rpc_broadcast_accepted(
            500,
            &format!(r#"{{"jsonrpc":"2.0","id":1,"result":{hash}}}"#)
        ));
    }

    #[test]
    fn rpc_rejects_null_or_short_result() {
        assert!(!rpc_broadcast_accepted(
            200,
            r#"{"jsonrpc":"2.0","id":1,"result":null}"#
        ));
        assert!(!rpc_broadcast_accepted(
            200,
            r#"{"jsonrpc":"2.0","id":1,"result":"0x00"}"#
        ));
        assert!(!rpc_broadcast_accepted(200, "not json"));
    }

    #[test]
    fn pinned_balance_body_carries_the_block_tag() {
        let token = Address::repeat_byte(0x11);
        let owner = Address::repeat_byte(0x51);
        let body = balance_of_rpc_body_at(token, owner, "0x33f5a9c");
        assert!(body.contains("eth_call") && body.contains("70a08231"));
        assert!(
            body.contains("\"0x33f5a9c\""),
            "block tag is the second param"
        );
        assert!(!body.contains("latest"));
        // An error body (replica behind the pinned block) is no number at all.
        assert_eq!(
            parse_eth_call_u256(
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"header not found"}}"#
            ),
            None
        );
        let src = include_str!("send.rs");
        let f = src
            .split("pub fn balance_of_at")
            .nth(1)
            .expect("balance_of_at")
            .split("\n\n")
            .next()
            .unwrap();
        assert!(
            !f.contains("sequencer"),
            "balance_of_at must not touch the sequencer"
        );
    }

    #[test]
    fn latest_nonce_rpc_is_exec_latest() {
        let body = latest_nonce_rpc_body(Address::repeat_byte(0x11));
        assert!(body.contains("eth_getTransactionCount"));
        assert!(body.contains("latest"));
        assert!(!body.contains("pending"));
        let src = include_str!("send.rs");
        let f = src
            .split("pub fn latest_nonce")
            .nth(1)
            .expect("latest_nonce")
            .split("pub fn post_raw")
            .next()
            .unwrap();
        assert!(
            !f.contains("sequencer"),
            "latest_nonce must not touch the sequencer"
        );
    }

    #[test]
    fn pending_nonce_rpc_is_exec_pending() {
        let body = nonce_rpc_body(Address::repeat_byte(0x11));
        assert!(body.contains("eth_getTransactionCount"));
        assert!(body.contains("pending"));
        assert_eq!(parse_hex_u64_result(r#"{"result":"0x14"}"#), Some(20));
        assert_eq!(parse_hex_u64_result(r#"{"result":"0x0"}"#), Some(0));
        assert!(parse_hex_u64_result(r#"{"error":{}}"#).is_none());
    }

    #[test]
    fn receipt_and_balance_rpc_target_exec_methods() {
        let hash = B256::repeat_byte(0xab);
        let receipt = receipt_rpc_body(hash);
        assert!(receipt.contains("eth_getTransactionReceipt"));
        assert!(receipt.contains(&format!("{hash:#x}")));
        let token = Address::repeat_byte(0x11);
        let owner = Address::repeat_byte(0x51);
        let call = balance_of_rpc_body(token, owner);
        assert!(call.contains("eth_call"));
        assert!(call.contains("70a08231"));
        assert!(
            !include_str!("send.rs")
                .split("fn get_receipt")
                .nth(1)
                .expect("get_receipt")
                .split("pub fn balance_of")
                .next()
                .unwrap()
                .contains("sequencer"),
            "get_receipt must not touch the sequencer"
        );
        let native = native_balance_rpc_body(owner);
        assert!(native.contains("eth_getBalance"));
        assert!(native.contains("latest"));
        assert!(!native.contains("sequencer"));
        assert!(
            !include_str!("send.rs")
                .split("pub fn native_balance")
                .nth(1)
                .expect("native_balance")
                .split("pub fn snapshot_funding")
                .next()
                .unwrap()
                .contains("sequencer"),
            "native_balance must not touch the sequencer"
        );
        assert!(
            !include_str!("detect.rs").contains("snapshot_funding")
                && !include_str!("fire.rs").contains("snapshot_funding"),
            "funding snapshot stays off the fire path"
        );
    }

    #[test]
    fn write_funding_snapshot_is_decimal_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("balances.json");
        let snap = FundingSnapshot {
            ts: 1_700_000_000,
            eoa: Address::repeat_byte(0x03),
            swapper: Address::repeat_byte(0xdf),
            eoa_wei: U256::from(10u64).pow(U256::from(15u64)),
            swapper_wei: U256::ZERO,
            usdg: U256::from(148_341_416u64),
            weth: U256::from(2u64).pow(U256::from(10u64)),
        };
        write_funding_snapshot(&path, &snap).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["ts"], 1_700_000_000);
        assert_eq!(v["usdg"], "148341416");
        assert_eq!(v["source"], "exec");
        assert_eq!(v["eoa_eth"], "1000000000000000");
    }

    #[test]
    fn post_one_does_not_build_a_client() {
        let send = include_str!("send.rs");
        let after_fn = send.split("fn post_one").nth(1).expect("post_one");
        let body = after_fn
            .split("fn raw_to_rpc_body")
            .next()
            .unwrap_or(after_fn);
        assert!(
            !body.contains("Client::builder"),
            "post_one must reuse DualPath.client"
        );
    }

    #[test]
    fn dual_path_is_clone_and_from_env_builds_client() {
        let d = DualPath::from_urls(
            "http://127.0.0.1:9/exec".into(),
            "http://127.0.0.1:9/seq".into(),
        )
        .expect("client");
        let _ = d.clone();
    }

    #[test]
    fn rpc_error_message_reads_json_error() {
        assert_eq!(
            rpc_error_message(
                200,
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"nonce too low"}}"#
            ),
            Some("nonce too low".into())
        );
        assert_eq!(rpc_error_message(503, "nope"), Some("http 503".into()));
        assert_eq!(
            rpc_error_message(200, r#"{"jsonrpc":"2.0","id":1,"result":"0x00"}"#),
            None
        );
    }

    #[test]
    fn warm_pings_chain_id_not_send_raw() {
        let send = include_str!("send.rs");
        assert!(
            send.contains(concat!("pub fn ", "warm(&self)")),
            "DualPath must expose warm() to pre-open sockets"
        );
        let after = send
            .split(concat!("pub fn ", "warm(&self)"))
            .nth(1)
            .expect("warm");
        let body = after.split("fn take_conns").next().unwrap_or(after);
        assert!(body.contains("ping_one"), "warm must ping exec");
        assert!(
            body.contains("resolve_ranked") && body.contains("SeqConn"),
            "warm must rank the NLB nodes and ping the sequencer on the send thread"
        );
        let ping = send.split("fn ping_one").nth(1).expect("ping_one");
        let ping_body = ping.split("fn post_one").next().unwrap_or(ping);
        assert!(
            ping_body.contains(concat!("eth_", "chainId")),
            "warm must ping eth_chainId"
        );
        assert!(
            !ping_body.contains("eth_sendRawTransaction"),
            "warm must not broadcast"
        );
    }

    #[test]
    fn warm_pings_sequencer_and_exec() {
        let seq_hits = std::sync::Arc::new(AtomicU64::new(0));
        let exec_hits = std::sync::Arc::new(AtomicU64::new(0));
        let exec = serve_hit_counter(std::sync::Arc::clone(&exec_hits));
        let seq = serve_hit_counter(std::sync::Arc::clone(&seq_hits));
        let d = DualPath::from_urls(exec, seq).expect("client");
        d.warm();
        assert!(seq_hits.load(Ordering::SeqCst) >= 1);
        assert!(exec_hits.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn post_raw_does_not_join_exec_and_starts_it_after_seq_write() {
        let seq_body = std::sync::Arc::new(AtomicU64::new(0));
        let exec_hit = std::sync::Arc::new(AtomicU64::new(0));
        let seq = serve_record_body_then_delay(
            std::sync::Arc::clone(&seq_body),
            std::time::Duration::from_millis(40),
        );
        let exec = serve_record_first_hit(std::sync::Arc::clone(&exec_hit));
        let d = DualPath::from_urls(exec, seq).expect("client");
        let r = d.post_raw(&[0x02]);
        assert!(r.sequencer_ok);
        assert!(!r.exec_ok);
        assert_eq!(r.t_exec_write_ns, 0);
        assert!(r.seq_peer.as_deref() == Some("127.0.0.1"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        while exec_hit.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let sb = seq_body.load(Ordering::SeqCst);
        let eh = exec_hit.load(Ordering::SeqCst);
        assert!(sb > 0 && eh > 0, "both paths must be reached");
        assert!(
            eh >= sb,
            "exec must start after sequencer write: exec={eh} seq={sb}"
        );
    }

    #[test]
    fn poll_heads_does_not_post_to_sequencer() {
        let seq_hits = std::sync::Arc::new(AtomicU64::new(0));
        let exec = serve_rpc_result(
            r#"{"jsonrpc":"2.0","id":1,"result":{"number":"0x64","baseFeePerGas":"0x43f30500"}}"#,
        );
        let seq = serve_hit_counter(std::sync::Arc::clone(&seq_hits));
        let d = DualPath::from_urls(exec, seq).expect("client");
        let (exec_head, seq_head) = d.poll_heads();
        assert_eq!(exec_head, Some(100));
        assert_eq!(seq_head, None);
        assert_eq!(seq_hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn poll_heads_uses_get_block_by_number_not_block_number() {
        let prod = include_str!("send.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(
            prod.contains(concat!("eth_getBlock", "ByNumber")) && prod.contains("set_base_fee_wei"),
            "poll must take number and baseFee in one exec call and cache the fee"
        );
        assert!(
            !prod.contains(concat!("eth_block", "Number")),
            "getBlockByNumber replaces blockNumber so CU stays one call"
        );
    }

    #[test]
    fn snapshot_funding_caches_eoa_wei() {
        let after = include_str!("send.rs")
            .split("pub fn snapshot_funding")
            .nth(1)
            .expect("snapshot_funding");
        let body = after.split("pub fn pending_nonce").next().unwrap_or(after);
        assert!(
            body.contains("set_eoa_wei"),
            "funding snapshot must publish EOA wei for the fire-path reservation"
        );
    }

    #[test]
    fn post_raw_stamps_error_when_endpoints_are_down() {
        let d = DualPath::from_urls(
            "http://127.0.0.1:9/exec".into(),
            "http://127.0.0.1:9/seq".into(),
        )
        .expect("client");
        let r = d.post_raw(&[0x02]);
        assert!(!r.exec_ok);
        assert!(!r.sequencer_ok);
        assert!(r.sequencer_err.is_some());
    }

    #[test]
    fn shared_client_sets_tcp_nodelay() {
        let send = include_str!("send.rs");
        let after = send
            .split("fn shared_client")
            .nth(1)
            .expect("shared_client");
        let body = after.split("impl DualPath").next().unwrap_or(after);
        assert!(
            body.contains("tcp_nodelay"),
            "keep-alive client must set TCP_NODELAY"
        );
    }

    #[test]
    fn warm_does_not_panic_when_endpoints_are_down() {
        let d = DualPath::from_urls(
            "http://127.0.0.1:9/exec".into(),
            "http://127.0.0.1:9/seq".into(),
        )
        .expect("client");
        d.warm();
    }

    #[test]
    fn post_raw_stamps_clocks_even_when_endpoints_are_down() {
        let d = DualPath::from_urls(
            "http://127.0.0.1:9/exec".into(),
            "http://127.0.0.1:9/seq".into(),
        )
        .expect("client");
        let r = d.post_raw(&[0x02]);
        assert!(!r.exec_ok);
        assert!(!r.sequencer_ok);
        assert!(r.t_post_start_ns > 0);
        assert!(r.t_seq_done_ns >= r.t_post_start_ns);
        assert_eq!(r.t_exec_done_ns, 0);
    }

    #[test]
    fn parse_latest_block_reads_number_and_base_fee() {
        assert_eq!(
            parse_latest_block(
                r#"{"jsonrpc":"2.0","id":1,"result":{"number":"0x64","baseFeePerGas":"0x43f30500"}}"#
            ),
            Some((100, Some(1_140_000_000)))
        );
        assert_eq!(
            parse_latest_block(r#"{"jsonrpc":"2.0","id":1,"result":"0x64"}"#),
            None
        );
        assert_eq!(
            parse_latest_block(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000}}"#),
            None
        );
        assert_eq!(parse_latest_block("not json"), None);
    }

    #[test]
    fn head_cache_keeps_last_good() {
        let h = HeadCache::new();
        h.store(Some(10), Some(11));
        assert_eq!(h.snapshot(), (10, 11));
        h.store(None, None);
        assert_eq!(h.snapshot(), (10, 11));
        h.store(Some(12), None);
        assert_eq!(h.snapshot(), (12, 11));
    }

    #[test]
    fn post_raw_stamps_write_at_or_before_reply() {
        let url = serve_delayed_accept(std::time::Duration::from_millis(30));
        let d = DualPath::from_urls(url.clone(), url).expect("client");
        let r = d.post_raw(&[0x02]);
        assert!(r.sequencer_ok);
        assert!(r.t_seq_write_ns >= r.t_post_start_ns);
        assert!(r.t_seq_done_ns >= r.t_seq_write_ns);
        assert_eq!(r.t_exec_write_ns, 0);
    }

    fn serve_rpc_result(body: &'static str) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn serve_hit_counter(hits: std::sync::Arc<AtomicU64>) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                hits.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf);
                let body = r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn serve_record_body_then_delay(
        body_ns: std::sync::Arc<AtomicU64>,
        delay: std::time::Duration,
    ) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let _ = s.read(&mut buf);
                body_ns.store(unix_ns(), Ordering::SeqCst);
                std::thread::sleep(delay);
                let hash = format!("0x{}", "ab".repeat(32));
                let body = format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{hash}"}}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn serve_record_first_hit(hit_ns: std::sync::Arc<AtomicU64>) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                hit_ns.store(unix_ns(), Ordering::SeqCst);
                let mut buf = [0u8; 16384];
                let _ = s.read(&mut buf);
                let hash = format!("0x{}", "cd".repeat(32));
                let body = format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{hash}"}}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn serve_delayed_accept(delay: std::time::Duration) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf);
                std::thread::sleep(delay);
                let hash = format!("0x{}", "ab".repeat(32));
                let body = format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{hash}"}}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    /// A fake NLB node: keep-alive HTTP/1.1, one thread per socket, counts accepts
    /// and requests, stores the last request body, replies `reply` after `delay`.
    /// `close_after_first` closes each socket silently after its first reply
    /// (a stale idle socket, as seen from the client).
    struct FakeNode {
        addr: SocketAddr,
        accepts: std::sync::Arc<AtomicU64>,
        requests: std::sync::Arc<AtomicU64>,
        last_body: std::sync::Arc<Mutex<String>>,
    }

    fn serve_node(reply: &'static str, delay: Duration, close_after_first: bool) -> FakeNode {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let accepts = std::sync::Arc::new(AtomicU64::new(0));
        let requests = std::sync::Arc::new(AtomicU64::new(0));
        let last_body = std::sync::Arc::new(Mutex::new(String::new()));
        let (a, r, lb) = (
            std::sync::Arc::clone(&accepts),
            std::sync::Arc::clone(&requests),
            std::sync::Arc::clone(&last_body),
        );
        std::thread::spawn(move || {
            for (mut s, _) in listener.incoming().flatten().map(|s| (s, ())) {
                a.fetch_add(1, Ordering::SeqCst);
                let (r, lb) = (std::sync::Arc::clone(&r), std::sync::Arc::clone(&lb));
                std::thread::spawn(move || {
                    let mut served = 0;
                    loop {
                        let mut raw = Vec::new();
                        let mut b = [0u8; 1];
                        loop {
                            match s.read(&mut b) {
                                Ok(0) | Err(_) => return,
                                Ok(_) => raw.push(b[0]),
                            }
                            if raw.ends_with(b"\r\n\r\n") {
                                break;
                            }
                        }
                        let head = String::from_utf8_lossy(&raw).to_string();
                        let n: usize = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse().ok())?
                            })
                            .unwrap_or(0);
                        let mut body = vec![0u8; n];
                        if n > 0 && s.read_exact(&mut body).is_err() {
                            return;
                        }
                        *lb.lock().unwrap() = String::from_utf8_lossy(&body).to_string();
                        r.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(delay);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
                            reply.len()
                        );
                        if s.write_all(resp.as_bytes()).is_err() {
                            return;
                        }
                        served += 1;
                        if close_after_first && served == 1 {
                            return;
                        }
                    }
                });
            }
        });
        FakeNode {
            addr,
            accepts,
            requests,
            last_body,
        }
    }

    const ACCEPT: &str = concat!(
        r#"{"jsonrpc":"2.0","id":1,"result":"0x"#,
        "abababababababababababababababababababababababababababababababab",
        r#""}"#
    );
    const NONCE_LOW: &str =
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"nonce too low"}}"#;

    impl DualPath {
        /// Test seam: fixed node ranking instead of DNS + RTT probe.
        fn with_ranked(mut self, ranked: Vec<SocketAddr>) -> Self {
            self.seq = Arc::new(Mutex::new(SeqPool {
                ranked,
                idle: Vec::new(),
                fixed: true,
            }));
            self
        }

        fn idle_count(&self) -> usize {
            self.seq.lock().unwrap().idle.len()
        }
    }

    fn hedged(exec: &str, ranked: Vec<SocketAddr>, hedge: usize) -> DualPath {
        let seq = format!("http://{}", ranked[0]);
        DualPath::from_urls_hedged(exec.to_string(), seq, hedge)
            .expect("client")
            .with_ranked(ranked)
    }

    #[test]
    fn hedge_writes_identical_body_to_two_nodes_and_merges_ok() {
        let a = serve_node(ACCEPT, Duration::from_millis(30), false);
        let b = serve_node(NONCE_LOW, Duration::from_millis(30), false);
        let exec = serve_hit_counter(std::sync::Arc::new(AtomicU64::new(0)));
        let d = hedged(&exec, vec![a.addr, b.addr], 2);
        d.warm();
        let r = d.post_raw(&[0x02, 0xf8, 0x01]);
        assert!(r.sequencer_ok, "primary accepted");
        assert_eq!(r.sequencer_err, None);
        assert_eq!(
            r.seq_hedge_ok,
            Some(false),
            "hedge lost on nonce, as expected"
        );
        assert!(r.seq_peer.is_some() && r.seq_hedge_peer.is_some());
        assert_eq!(a.requests.load(Ordering::SeqCst), 2, "ping + post");
        assert_eq!(b.requests.load(Ordering::SeqCst), 2, "ping + hedged post");
        let (ba, bb) = (a.last_body.lock().unwrap(), b.last_body.lock().unwrap());
        assert!(
            ba.contains("eth_sendRawTransaction") && *ba == *bb,
            "same bytes to both"
        );
        assert!(r.t_seq_done_ns >= r.t_seq_write_ns && r.t_seq_write_ns >= r.t_post_start_ns);
    }

    #[test]
    fn cold_pool_fires_primary_alone_and_never_connects_the_hedge_on_the_fire_path() {
        let a = serve_node(ACCEPT, Duration::from_millis(5), false);
        let b = serve_node(ACCEPT, Duration::from_millis(5), false);
        let exec = serve_hit_counter(std::sync::Arc::new(AtomicU64::new(0)));
        let d = hedged(&exec, vec![a.addr, b.addr], 2);
        let r = d.post_raw(&[0x02]);
        assert!(r.sequencer_ok);
        assert_eq!(
            r.seq_hedge_peer, None,
            "no warm hedge socket: skip, do not connect"
        );
        assert_eq!(b.accepts.load(Ordering::SeqCst), 0);
        assert_eq!(
            a.accepts.load(Ordering::SeqCst),
            1,
            "primary connects on demand"
        );
    }

    #[test]
    fn hedge_rescues_a_primary_reject() {
        let a = serve_node(NONCE_LOW, Duration::from_millis(20), false);
        let b = serve_node(ACCEPT, Duration::from_millis(30), false);
        let exec = serve_hit_counter(std::sync::Arc::new(AtomicU64::new(0)));
        let d = hedged(&exec, vec![a.addr, b.addr], 2);
        d.warm();
        let r = d.post_raw(&[0x02]);
        assert!(r.sequencer_ok, "hedge acceptance counts");
        assert_eq!(r.sequencer_err, None);
        assert_eq!(r.seq_hedge_ok, Some(true));
        assert!(r.t_seq_done_ns >= r.t_seq_write_ns);
    }

    #[test]
    fn hedge_of_one_never_touches_the_second_node() {
        let a = serve_node(ACCEPT, Duration::from_millis(5), false);
        let b = serve_node(ACCEPT, Duration::from_millis(5), false);
        let exec = serve_hit_counter(std::sync::Arc::new(AtomicU64::new(0)));
        let d = hedged(&exec, vec![a.addr, b.addr], 1);
        d.warm();
        let r = d.post_raw(&[0x02]);
        assert!(r.sequencer_ok);
        assert_eq!(r.seq_hedge_peer, None);
        assert_eq!(r.seq_hedge_ok, None);
        assert_eq!(
            b.accepts.load(Ordering::SeqCst),
            0,
            "no socket to the unranked node"
        );
        assert_eq!(a.requests.load(Ordering::SeqCst), 2, "warm ping + one post");
    }

    #[test]
    fn pool_reuses_warm_keep_alive_sockets_across_posts() {
        let a = serve_node(ACCEPT, Duration::from_millis(5), false);
        let b = serve_node(NONCE_LOW, Duration::from_millis(5), false);
        let exec = serve_hit_counter(std::sync::Arc::new(AtomicU64::new(0)));
        let d = hedged(&exec, vec![a.addr, b.addr], 2);
        d.warm();
        assert_eq!(d.idle_count(), 2, "one warm socket per hedged node");
        for _ in 0..3 {
            let r = d.post_raw(&[0x02]);
            assert!(r.sequencer_ok);
            assert_eq!(r.seq_hedge_ok, Some(false));
        }
        assert_eq!(a.accepts.load(Ordering::SeqCst), 1, "primary socket reused");
        assert_eq!(
            b.accepts.load(Ordering::SeqCst),
            1,
            "hedge socket reused after nonce error"
        );
        assert_eq!(a.requests.load(Ordering::SeqCst), 4);
        assert_eq!(b.requests.load(Ordering::SeqCst), 4);
        assert_eq!(d.idle_count(), 2);
        d.warm();
        assert_eq!(d.idle_count(), 2, "warm keeps the pool at one per node");
    }

    #[test]
    fn stale_idle_socket_is_resent_on_a_fresh_one() {
        // Node closes each socket silently after its first reply. warm() leaves a
        // socket the server has already closed; the fire must still land.
        let a = serve_node(ACCEPT, Duration::from_millis(5), true);
        let exec = serve_hit_counter(std::sync::Arc::new(AtomicU64::new(0)));
        let d = hedged(&exec, vec![a.addr], 2);
        d.warm();
        assert_eq!(d.idle_count(), 1);
        std::thread::sleep(Duration::from_millis(30));
        let r = d.post_raw(&[0x02]);
        assert!(
            r.sequencer_ok,
            "resend on a fresh socket must succeed: {:?}",
            r.sequencer_err
        );
        assert_eq!(
            a.accepts.load(Ordering::SeqCst),
            2,
            "one dead socket, one fresh"
        );
        assert_eq!(
            a.requests.load(Ordering::SeqCst),
            2,
            "ping, then the resent post"
        );
        assert_eq!(r.seq_hedge_peer, None, "single node: nothing to hedge with");
    }

    #[test]
    fn hedge_count_comes_from_env_with_safe_bounds() {
        assert_eq!(HEDGE_DEFAULT, 2);
        assert_eq!(HEDGE_MAX, 3);
        let d =
            DualPath::from_urls_hedged("http://127.0.0.1:9".into(), "http://127.0.0.1:9".into(), 9)
                .unwrap();
        assert_eq!(d.hedge, HEDGE_MAX);
        let d =
            DualPath::from_urls_hedged("http://127.0.0.1:9".into(), "http://127.0.0.1:9".into(), 0)
                .unwrap();
        assert_eq!(d.hedge, 1);
        let prod = include_str!("send.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(
            prod.contains("MIRROR_SEQUENCER_HEDGE"),
            "hedge fan-out must be an env knob so it can be switched off at place"
        );
    }

    #[test]
    fn cap_idle_keeps_newest_per_peer_and_drops_unranked() {
        let a = serve_node(ACCEPT, Duration::from_millis(1), false);
        let b = serve_node(ACCEPT, Duration::from_millis(1), false);
        let t = |addr: SocketAddr| SeqTarget {
            host: "127.0.0.1".into(),
            port: addr.port(),
            path: "/".into(),
            tls: false,
        };
        let mut idle = vec![
            SeqConn::connect(&t(a.addr), a.addr).unwrap(),
            SeqConn::connect(&t(a.addr), a.addr).unwrap(),
            SeqConn::connect(&t(a.addr), a.addr).unwrap(),
            SeqConn::connect(&t(b.addr), b.addr).unwrap(),
        ];
        cap_idle(&mut idle, &[a.addr]);
        assert_eq!(idle.len(), IDLE_PER_PEER);
        assert!(
            idle.iter().all(|c| c.peer == a.addr),
            "unranked node dropped"
        );
    }

    #[test]
    fn funding_snapshot_weth_total_sums_weth_and_swapper_eth() {
        let snap = FundingSnapshot {
            ts: 1,
            eoa: Address::ZERO,
            swapper: Address::ZERO,
            eoa_wei: U256::from(5),
            swapper_wei: U256::from(7),
            usdg: U256::from(9),
            weth: U256::from(11),
        };
        assert_eq!(snap.weth_total(), U256::from(18));
        let dir = std::env::temp_dir().join(format!("mirror-snap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("balances.json");
        write_funding_snapshot(&path, &snap).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["weth_total"], "18");
        assert_eq!(v["weth"], "11");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
