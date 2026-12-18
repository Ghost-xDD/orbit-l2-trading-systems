use crate::send::{Broadcaster, DualResult};
use crate::sign::signed_max_fee_per_gas;
use crate::types::{Position, VenueId};
use crate::wallets::WalletPool;
use alloy::primitives::{Address, B256};
use alloy::signers::local::PrivateKeySigner;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// HTTP DualPath flags are "did a node return our hash", not "was the nonce consumed."
/// Rolling back after a sequenced tx (MUSTANG) reuses a spent nonce and poisons every later send.
/// Committing a nonce we never broadcast (sleeper) leaves a permanent gap. Classify both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceAction {
    Commit,
    Rollback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderFate {
    /// A node accepted *this* raw tx (hash result or already-known).
    Accepted,
    /// This raw tx did not enter the pool. Safe to drop the in-flight buy.
    Rejected,
    /// Timeout / transport / opaque reject after we may have written the sequencer.
    /// Keep the buy; receipt sidecar confirms or `NeverFilled`. Then `bump_if_behind`.
    Unknown,
}

pub fn classify_send(result: &DualResult) -> (NonceAction, OrderFate) {
    if result.exec_ok || result.sequencer_ok {
        return (NonceAction::Commit, OrderFate::Accepted);
    }
    let exec = result.exec_err.as_deref().unwrap_or("");
    let seq = result.sequencer_err.as_deref().unwrap_or("");
    if already_known(exec) || already_known(seq) {
        return (NonceAction::Commit, OrderFate::Accepted);
    }
    if nonce_slot_taken(exec) || nonce_slot_taken(seq) {
        return (NonceAction::Commit, OrderFate::Unknown);
    }
    if definite_unused(exec) || definite_unused(seq) {
        return (NonceAction::Rollback, OrderFate::Rejected);
    }
    (NonceAction::Rollback, OrderFate::Unknown)
}

/// Keep an in-flight buy unless this exact hash is known not to land.
pub fn keep_buy_position(result: &DualResult) -> bool {
    classify_send(result).1 != OrderFate::Rejected
}

/// Undo inventory only when DualPath proved the raw cannot exist.
/// `nonce too low` is a spent slot, not a missed hash — sidecar receipts `our_hash`.
pub fn dualpath_undo_bag(result: &DualResult) -> bool {
    classify_send(result).1 == OrderFate::Rejected
}

pub fn max_fee_below_base(result: &DualResult) -> bool {
    let exec = norm_err(result.exec_err.as_deref().unwrap_or(""));
    let seq = norm_err(result.sequencer_err.as_deref().unwrap_or(""));
    fee_cap_below(&exec) || fee_cap_below(&seq)
}

fn fee_cap_below(s: &str) -> bool {
    s.contains("max fee per gas less") || s.contains("fee cap less")
}

pub fn sell_quote_clears_reject(rejected_max_fee_wei: u128, quoted: Option<u128>) -> bool {
    match quoted {
        Some(_) if rejected_max_fee_wei == 0 => true,
        Some(q) => q > rejected_max_fee_wei,
        None => false,
    }
}

pub fn apply_sell_dualpath_undo(pos: &mut Position, result: &DualResult, raw: &[u8]) {
    if let Some(f) = pos.pending.take() {
        pos.sold = pos.sold.saturating_sub(f.num);
    }
    pos.pending_exit = None;
    pos.pending_exit_close = false;
    if max_fee_below_base(result) {
        if let Some(cap) = signed_max_fee_per_gas(raw) {
            pos.rejected_max_fee_wei = cap;
        }
    } else {
        pos.claimed = false;
        pos.rejected_max_fee_wei = 0;
    }
}

/// Jump local next-nonce forward to exec `pending`. Never decrease (a gap is a pending tx).
/// No-op while reserved — DualPath on that send will classify `nonce too low` and commit.
pub fn bump_if_behind(pool: &mut WalletPool, index: usize, chain_pending: u64) -> bool {
    if chain_pending <= pool.nonce(index) || pool.reserved(index) {
        return false;
    }
    pool.set_nonce(index, chain_pending);
    pool.nonce(index) == chain_pending
}

/// Anything that can answer `eth_getTransactionCount(pending)`. Off the fire path only.
pub trait NonceSource {
    fn pending_nonce(&self, addr: Address) -> Option<u64>;
}

impl NonceSource for crate::send::DualPath {
    fn pending_nonce(&self, addr: Address) -> Option<u64> {
        crate::send::DualPath::pending_nonce(self, addr)
    }
}

impl NonceSource for crate::br_send::SendPath {
    fn pending_nonce(&self, addr: Address) -> Option<u64> {
        crate::br_send::SendPath::pending_nonce(self, addr)
    }
}

pub type SharedWallet = Mutex<Option<(WalletPool, HashMap<Address, PrivateKeySigner>)>>;

/// `bump_if_behind` from a chain read **without holding the wallet across the RPC**.
/// The recv loop takes this mutex every frame; an HTTP round-trip under it is a
/// 1–3 block blackout. Read the EOA, drop, ask the chain, re-lock, bump.
/// Returns `None` when there is no pool or the read failed.
pub fn heal_nonce(wallet: &SharedWallet, src: &dyn NonceSource, index: usize) -> Option<bool> {
    let eoa = {
        let g = wallet.lock().unwrap();
        g.as_ref()
            .and_then(|(pool, _)| pool.pair(index))
            .map(|(eoa, _)| eoa)?
    };
    let chain = src.pending_nonce(eoa)?;
    let mut g = wallet.lock().unwrap();
    g.as_mut()
        .map(|(pool, _)| bump_if_behind(pool, index, chain))
}

fn norm_err(msg: &str) -> String {
    msg.to_ascii_lowercase()
}

fn already_known(msg: &str) -> bool {
    let s = norm_err(msg);
    s.contains("already known")
        || s.contains("already imported")
        || s.contains("already in the pool")
}

fn nonce_slot_taken(msg: &str) -> bool {
    let s = norm_err(msg);
    s.contains("nonce too low")
        || s.contains("nonce has already been used")
        || s.contains("replacement transaction underpriced")
        || s.contains("replacement underpriced")
}

fn definite_unused(msg: &str) -> bool {
    let s = norm_err(msg);
    if s.is_empty() {
        return false;
    }
    if nonce_slot_taken(&s) || already_known(&s) {
        return false;
    }
    s.contains("insufficient funds")
        || s.contains("insufficient balance")
        || s.contains("sender doesn't have enough funds")
        || s.contains("intrinsic gas too low")
        || s.contains("max fee per gas less")
        || s.contains("fee cap less")
        || s.contains("exceeds block gas")
        || s.contains("gas limit too low")
        || (s.contains("transaction underpriced") && !s.contains("replacement"))
        || s.contains("nonce too high")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendKind {
    Buy,
    Add,
    Sell {
        close: bool,
    },
    /// `token.approve(swapper, MAX)` after the receipt names the bag.
    Approve,
    /// Leftover `sweepToken` of a candidate the swapper still holds. `follow` is the approve.
    Sweep,
}

pub struct PendingSend {
    pub claim_index: usize,
    pub raw: Vec<u8>,
    pub our_hash: Option<B256>,
    pub handed_off: Instant,
    pub venue: Option<VenueId>,
    pub token: Option<Address>,
    pub leader: Address,
    pub kind: SendKind,
    pub entry_hash: Option<B256>,
    pub sold_delta: alloy::primitives::U256,
    pub packed_sell: Option<Vec<u8>>,
    pub packed_sell_hash: Option<B256>,
    pub packed_sell_rx: Option<Receiver<Vec<u8>>>,
    /// Lane B: POST buy, do not POST the packed sell; keep the pair reserved.
    pub hold_packed_sell: bool,
    /// Second raw at nonce N+1. Used by Sweep to carry the approve.
    pub follow: Option<Vec<u8>>,
}

pub fn hand_off_send(
    tx: &SyncSender<SendMsg>,
    claim_index: usize,
    raw: Vec<u8>,
    our_hash: Option<B256>,
    venue: Option<VenueId>,
    token: Option<Address>,
    leader: Address,
    follow: Option<Vec<u8>>,
) -> bool {
    hand_off_kind(
        tx,
        claim_index,
        raw,
        our_hash,
        venue,
        token,
        leader,
        SendKind::Buy,
        follow,
    )
}

pub fn hand_off_kind(
    tx: &SyncSender<SendMsg>,
    claim_index: usize,
    raw: Vec<u8>,
    our_hash: Option<B256>,
    venue: Option<VenueId>,
    token: Option<Address>,
    leader: Address,
    kind: SendKind,
    follow: Option<Vec<u8>>,
) -> bool {
    tx.try_send(SendMsg::Fire(PendingSend {
        claim_index,
        raw,
        our_hash,
        handed_off: Instant::now(),
        venue,
        token,
        leader,
        kind,
        entry_hash: our_hash,
        sold_delta: alloy::primitives::U256::ZERO,
        packed_sell: None,
        packed_sell_hash: None,
        packed_sell_rx: None,
        hold_packed_sell: false,
        follow,
    }))
    .is_ok()
}

pub fn hand_off_add(
    tx: &SyncSender<SendMsg>,
    claim_index: usize,
    raw: Vec<u8>,
    our_hash: Option<B256>,
    venue: Option<VenueId>,
    token: Option<Address>,
    leader: Address,
) -> bool {
    tx.try_send(SendMsg::Fire(PendingSend {
        claim_index,
        raw,
        our_hash,
        handed_off: Instant::now(),
        venue,
        token,
        leader,
        kind: SendKind::Add,
        entry_hash: our_hash,
        sold_delta: alloy::primitives::U256::ZERO,
        packed_sell: None,
        packed_sell_hash: None,
        packed_sell_rx: None,
        hold_packed_sell: false,
        follow: None,
    }))
    .is_ok()
}

pub fn hand_off_exit(
    tx: &SyncSender<SendMsg>,
    claim_index: usize,
    raw: Vec<u8>,
    sell_hash: Option<B256>,
    venue: Option<VenueId>,
    token: Option<Address>,
    leader: Address,
    entry_hash: Option<B256>,
    close: bool,
    sold_delta: alloy::primitives::U256,
) -> bool {
    tx.try_send(SendMsg::Fire(PendingSend {
        claim_index,
        raw,
        our_hash: sell_hash,
        handed_off: Instant::now(),
        venue,
        token,
        leader,
        kind: SendKind::Sell { close },
        entry_hash,
        sold_delta,
        packed_sell: None,
        packed_sell_hash: None,
        packed_sell_rx: None,
        hold_packed_sell: false,
        follow: None,
    }))
    .is_ok()
}

pub fn hand_off_packed(
    tx: &SyncSender<SendMsg>,
    claim_index: usize,
    buy: Vec<u8>,
    buy_hash: Option<B256>,
    sell_rx: Receiver<Vec<u8>>,
    venue: Option<VenueId>,
    token: Option<Address>,
    leader: Address,
    hold_sell: bool,
) -> bool {
    if buy.is_empty() {
        return false;
    }
    tx.try_send(SendMsg::Fire(PendingSend {
        claim_index,
        raw: buy,
        our_hash: buy_hash,
        handed_off: Instant::now(),
        venue,
        token,
        leader,
        kind: SendKind::Buy,
        entry_hash: buy_hash,
        sold_delta: alloy::primitives::U256::ZERO,
        packed_sell: None,
        packed_sell_hash: None,
        packed_sell_rx: Some(sell_rx),
        hold_packed_sell: hold_sell,
        follow: None,
    }))
    .is_ok()
}

/// What the detect thread puts on the send channel. `Arm` is the early wake-up: the
/// worker saw a same-block leader frame, the send thread should spin instead of
/// parking so the `Send` that may follow is picked up in nanoseconds, not a futex wake.
pub enum SendMsg {
    Arm { at: Instant },
    Fire(PendingSend),
}

/// Send-thread spin window after an `Arm`, `MIRROR_SEND_SPIN_MS`. 0 = never spin.
pub const DEFAULT_SPIN_MS: u64 = 5;
/// Idle `warm()` cadence for the send thread: an absolute deadline, not reset by traffic.
pub const WARM_EVERY: Duration = Duration::from_secs(15);

pub fn spin_window_from(text: Option<&str>) -> Duration {
    let ms = text
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SPIN_MS);
    Duration::from_millis(ms)
}

pub fn spin_window() -> Duration {
    spin_window_from(std::env::var("MIRROR_SEND_SPIN_MS").ok().as_deref())
}

/// Arm only when there is something to decide on: an armed desk, at least one leader
/// frame, and spinning enabled.
pub fn should_arm(arm: bool, frames: usize, window: Duration) -> bool {
    arm && frames > 0 && !window.is_zero()
}

/// Queue one `Arm`, at most one in flight. The send thread clears `in_flight` when it
/// consumes the arm. A refused arm costs the worker nothing; a full channel never
/// leaves the flag stuck.
pub fn hand_off_arm(tx: &SyncSender<SendMsg>, in_flight: &AtomicBool) -> bool {
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    if tx.try_send(SendMsg::Arm { at: Instant::now() }).is_ok() {
        true
    } else {
        in_flight.store(false, Ordering::Release);
        false
    }
}

/// Where a spin started at `at` must stop; `None` = do not spin (window off, or the
/// arm is already older than the window — e.g. it queued behind a long POST).
pub fn spin_deadline(at: Instant, window: Duration, now: Instant) -> Option<Instant> {
    if window.is_zero() {
        return None;
    }
    let deadline = at + window;
    (now < deadline).then_some(deadline)
}

/// Time left until the next `warm()`; zero when it is due.
pub fn warm_wait(last_warm: Instant, now: Instant) -> Duration {
    (last_warm + WARM_EVERY).saturating_duration_since(now)
}

/// Sweep is nonce N, approve is N+1. A committed nonce is never reused.
/// Returns whether the approve itself was committed, which is the only
/// signal that marks the token approved.
pub fn apply_owner_follow(
    pool: &mut WalletPool,
    claim_index: usize,
    primary: &DualResult,
    follow: Option<&DualResult>,
    paired: bool,
) -> bool {
    let primary_kept = classify_send(primary).0 == NonceAction::Commit;
    if !primary_kept {
        if paired {
            pool.rollback_pair(claim_index);
        } else {
            pool.rollback(claim_index);
        }
        return false;
    }
    if !paired {
        pool.commit(claim_index);
        return true;
    }
    let follow_kept = follow
        .map(|f| classify_send(f).0 == NonceAction::Commit)
        .unwrap_or(false);
    if follow_kept {
        pool.commit_pair(claim_index);
    } else {
        pool.commit_buy_only(claim_index);
    }
    follow_kept
}

pub fn apply_packed_results(
    pool: &mut WalletPool,
    claim_index: usize,
    buy: &DualResult,
    sell: Option<&DualResult>,
) -> (bool, bool) {
    let buy_ok = classify_send(buy).1 == OrderFate::Accepted;
    let sell_ok = sell
        .map(|s| classify_send(s).1 == OrderFate::Accepted)
        .unwrap_or(false);
    if !buy_ok {
        pool.rollback_pair(claim_index);
    } else if sell_ok {
        pool.commit_pair(claim_index);
    } else {
        pool.commit_buy_only(claim_index);
    }
    (buy_ok, sell_ok)
}

/// Packed buy accepted and the signed sell is held until a later block.
pub fn apply_packed_buy_hold(pool: &mut WalletPool, claim_index: usize, buy: &DualResult) -> bool {
    let buy_ok = classify_send(buy).1 == OrderFate::Accepted;
    if !buy_ok {
        pool.rollback_pair(claim_index);
    } else {
        pool.commit_buy_keep_pair(claim_index);
    }
    buy_ok
}

pub fn apply_send_result(pool: &mut WalletPool, claim_index: usize, result: DualResult) -> bool {
    let (nonce, fate) = classify_send(&result);
    match nonce {
        NonceAction::Commit => pool.commit(claim_index),
        NonceAction::Rollback => pool.rollback(claim_index),
    }
    fate == OrderFate::Accepted
}

pub fn apply_exit_result(pool: &mut WalletPool, claim_index: usize, result: DualResult) -> bool {
    let (nonce, fate) = classify_send(&result);
    match nonce {
        NonceAction::Commit => pool.commit(claim_index),
        NonceAction::Rollback => pool.unreserve(claim_index),
    }
    fate == OrderFate::Accepted
}

pub fn settle_send(
    pool: &mut WalletPool,
    claim_index: usize,
    raw: &[u8],
    sender: &dyn Broadcaster,
) -> bool {
    apply_send_result(pool, claim_index, sender.post_raw(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send::Broadcaster;
    use crate::sign::{quoted_max_fee_per_gas, sign_call, signed_max_fee_per_gas, FEE_FLOOR_WEI};
    use crate::types::{Call, ExitMode, Fraction, Position, Route, VenueId, USDG, WETH};
    use crate::wallets::{Wallet, WalletPool};
    use alloy::primitives::{Address, B256, U256};
    use alloy::signers::local::PrivateKeySigner;
    use std::collections::HashMap;

    const ANVIL_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

    #[test]
    fn should_arm_is_false_with_zero_window_or_no_frames_or_unarmed() {
        let w = Duration::from_millis(5);
        assert!(should_arm(true, 1, w));
        assert!(should_arm(true, 3, w));
        assert!(!should_arm(false, 1, w));
        assert!(!should_arm(true, 0, w));
        assert!(!should_arm(true, 1, Duration::ZERO));
    }

    #[test]
    fn spin_window_from_env_text() {
        assert_eq!(
            spin_window_from(None),
            Duration::from_millis(DEFAULT_SPIN_MS)
        );
        assert_eq!(spin_window_from(Some("0")), Duration::ZERO);
        assert_eq!(spin_window_from(Some(" 3 ")), Duration::from_millis(3));
        assert_eq!(
            spin_window_from(Some("junk")),
            Duration::from_millis(DEFAULT_SPIN_MS)
        );
    }

    #[test]
    fn hand_off_arm_caps_in_flight_at_one() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<SendMsg>(8);
        let in_flight = AtomicBool::new(false);
        assert!(hand_off_arm(&tx, &in_flight));
        assert!(in_flight.load(Ordering::Acquire));
        assert!(
            !hand_off_arm(&tx, &in_flight),
            "second arm refused while one is queued"
        );
        assert!(matches!(rx.try_recv(), Ok(SendMsg::Arm { .. })));
        assert!(rx.try_recv().is_err(), "exactly one arm was queued");
        // The receiver clears the flag; the next arm goes through.
        in_flight.store(false, Ordering::Release);
        assert!(hand_off_arm(&tx, &in_flight));
    }

    #[test]
    fn hand_off_arm_releases_flag_when_channel_full() {
        let (tx, _rx) = std::sync::mpsc::sync_channel::<SendMsg>(1);
        let in_flight = AtomicBool::new(false);
        assert!(hand_off_arm(&tx, &in_flight));
        in_flight.store(false, Ordering::Release);
        assert!(!hand_off_arm(&tx, &in_flight), "channel full");
        assert!(
            !in_flight.load(Ordering::Acquire),
            "flag must not stay set on a failed send"
        );
    }

    #[test]
    fn stale_arm_does_not_spin() {
        let w = Duration::from_millis(5);
        let at = Instant::now();
        assert_eq!(spin_deadline(at, w, at), Some(at + w));
        assert_eq!(
            spin_deadline(at, w, at + Duration::from_millis(4)),
            Some(at + w)
        );
        assert_eq!(spin_deadline(at, w, at + w), None, "deadline reached");
        assert_eq!(
            spin_deadline(at, w, at + Duration::from_millis(200)),
            None,
            "arm from before a long POST"
        );
        assert_eq!(spin_deadline(at, Duration::ZERO, at), None, "window off");
    }

    #[test]
    fn warm_wait_is_absolute_not_reset_by_messages() {
        let t0 = Instant::now();
        assert_eq!(warm_wait(t0, t0), WARM_EVERY);
        assert_eq!(
            warm_wait(t0, t0 + Duration::from_secs(14)),
            Duration::from_secs(1)
        );
        assert_eq!(warm_wait(t0, t0 + WARM_EVERY), Duration::ZERO);
        assert_eq!(warm_wait(t0, t0 + Duration::from_secs(40)), Duration::ZERO);
    }

    struct Fake {
        exec_ok: bool,
        sequencer_ok: bool,
    }

    impl Broadcaster for Fake {
        fn post_raw(&self, _raw: &[u8]) -> DualResult {
            DualResult {
                exec_ok: self.exec_ok,
                sequencer_ok: self.sequencer_ok,
                ..DualResult::default()
            }
        }
    }

    fn seeded_busy_pool() -> (WalletPool, usize) {
        let mut pool = WalletPool::new(vec![Wallet::seeded(
            Address::repeat_byte(0x11),
            Address::repeat_byte(0x51),
            7,
            HashMap::from([(USDG, U256::from(1_000_000_000u64))]),
        )]);
        let c = pool.claim(USDG, U256::from(1)).unwrap();
        (pool, c.index)
    }

    #[test]
    fn settle_commits_if_either_path_ok() {
        let (mut pool, idx) = seeded_busy_pool();
        assert!(settle_send(
            &mut pool,
            idx,
            &[0x02],
            &Fake {
                exec_ok: false,
                sequencer_ok: true,
            }
        ));
        assert_eq!(pool.nonce(idx), 8);
        assert!(pool.claim(USDG, U256::from(1)).is_some());
    }

    #[test]
    fn settle_rolls_back_if_both_fail() {
        let (mut pool, idx) = seeded_busy_pool();
        assert!(!settle_send(
            &mut pool,
            idx,
            &[0x02],
            &Fake {
                exec_ok: false,
                sequencer_ok: false,
            }
        ));
        assert_eq!(pool.nonce(idx), 7);
        assert!(pool.claim(USDG, U256::from(1)).is_some());
    }

    #[test]
    fn live_source_does_not_touch_fire_rs() {
        assert!(!include_str!("live.rs").contains(concat!("crate::", "fire")));
    }

    #[test]
    fn patched_fill_retries_the_sell_after_approve() {
        let bin = include_str!("bin/mirror-detect.rs");
        let side = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit_thread");
        let retry = side
            .split("if pos.fill_known && exit_armed && mirror::fire::token_approved")
            .nth(1)
            .expect("held-sell retry")
            .split("if exit_armed")
            .next()
            .expect("retry end");
        assert!(
            !retry.contains("VenueId::Patched"),
            "every venue fires the held sell once the approve lands"
        );
        assert!(
            retry.contains("pending_exit_after_fill") && retry.contains("sidecar_fire_exit"),
            "once approved, the fill sell is signed"
        );
    }

    #[test]
    fn sweep_reads_the_eoa_for_position_tokens() {
        let bin = include_str!("bin/mirror-detect.rs");
        let sweep = bin.split("if sweep_due").nth(1).expect("sweep");
        assert!(
            sweep.contains("balance_of_at(pos.token, eoa, pin)"),
            "position balance is the fire EOA"
        );
        assert!(
            !sweep.contains("balance_of_at(pos.token, swapper, pin)"),
            "a zero swapper balance is not an empty bag"
        );
    }

    #[test]
    fn every_filled_bag_is_approved_not_only_patched() {
        let bin = include_str!("bin/mirror-detect.rs");
        let side = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit_thread");
        let arm = side.split("for pos in snapshot").nth(1).expect("sweep");
        let gate = arm
            .split("queue_eoa_inventory")
            .next()
            .expect("approve queue");
        assert!(gate.contains("pos.fill_known"));
        assert!(gate.contains("token_approved"));
        assert!(
            !gate.contains("VenueId::Patched"),
            "approve follows the receipt, not the venue"
        );
    }

    #[test]
    fn discovery_sweeps_a_leftover_then_approves() {
        let bin = include_str!("bin/mirror-detect.rs");
        let arm = bin.split("p.token = tok").nth(1).expect("token naming");
        let window = &arm[..arm.find("queue_eoa_inventory").expect("queue after naming")];
        assert!(
            window.contains("token_approved"),
            "receipt naming checks the approve set"
        );
        assert!(
            window.contains("apply_outcome"),
            "the book lock drops before the sweep signs"
        );
        let q = bin
            .split("fn queue_eoa_inventory")
            .nth(1)
            .expect("queue_eoa_inventory");
        let body = q.split("\nfn ").next().unwrap();
        assert!(body.contains("encode_sweep"), "leftover uses sweepToken");
        assert!(
            body.contains("encode_approve"),
            "allowance is approve(swapper, MAX)"
        );
        assert!(
            body.contains("claim_pair"),
            "sweep and approve share a nonce pair"
        );
        assert!(body.contains("reserve("), "approve-only takes one nonce");
    }

    #[test]
    fn owner_follow_commits_the_pair_only_when_the_approve_lands() {
        let mut pool = WalletPool::new(vec![Wallet::seeded(
            Address::repeat_byte(0x11),
            Address::repeat_byte(0x51),
            4,
            HashMap::from([(WETH, U256::MAX)]),
        )]);
        let reject = DualResult {
            exec_err: Some("nonce too high".into()),
            sequencer_err: Some("nonce too high".into()),
            ..DualResult::default()
        };
        let ok = DualResult {
            exec_ok: true,
            ..DualResult::default()
        };
        let pair = pool.claim_pair(WETH, U256::ZERO).unwrap();
        assert!(!apply_owner_follow(
            &mut pool, pair.index, &reject, None, true
        ));
        assert_eq!(pool.nonce(pair.index), 4);
        let pair = pool.claim_pair(WETH, U256::ZERO).unwrap();
        assert!(!apply_owner_follow(
            &mut pool,
            pair.index,
            &ok,
            Some(&reject),
            true
        ));
        assert_eq!(pool.nonce(pair.index), 5);
        let pair = pool.claim_pair(WETH, U256::ZERO).unwrap();
        assert_eq!(pair.buy_nonce, 5);
        assert!(apply_owner_follow(
            &mut pool,
            pair.index,
            &ok,
            Some(&ok),
            true
        ));
        assert_eq!(pool.nonce(pair.index), 7);
        let claim = pool.reserve(pair.index).unwrap();
        assert!(apply_owner_follow(&mut pool, claim.index, &ok, None, false));
        assert_eq!(pool.nonce(claim.index), 8);
    }

    #[test]
    fn hand_off_does_not_call_broadcaster() {
        struct PanicBc;
        impl Broadcaster for PanicBc {
            fn post_raw(&self, _raw: &[u8]) -> DualResult {
                panic!("detect must not await DualPath");
            }
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        assert!(hand_off_send(
            &tx,
            3,
            vec![0x02, 0xab],
            None,
            None,
            None,
            Address::ZERO,
            None,
        ));
        let SendMsg::Fire(p) = rx.try_recv().expect("queued") else {
            panic!("hand-off must queue a Fire");
        };
        assert_eq!(p.claim_index, 3);
        assert_eq!(p.raw, vec![0x02, 0xab]);
        let _unused = PanicBc;
    }

    #[test]
    fn hand_off_carries_our_hash() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let h = B256::repeat_byte(0xab);
        assert!(hand_off_send(
            &tx,
            3,
            vec![0x02],
            Some(h),
            None,
            None,
            Address::ZERO,
            None,
        ));
        let SendMsg::Fire(p) = rx.try_recv().expect("queued") else {
            panic!("hand-off must queue a Fire");
        };
        assert_eq!(p.our_hash, Some(h));
    }

    #[test]
    fn hand_off_carries_venue() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let token = Address::repeat_byte(0x44);
        let leader = Address::repeat_byte(0x55);
        assert!(hand_off_send(
            &tx,
            3,
            vec![0x02],
            None,
            Some(VenueId::E492),
            Some(token),
            leader,
            None,
        ));
        let SendMsg::Fire(p) = rx.try_recv().expect("queued") else {
            panic!("hand-off must queue a Fire");
        };
        assert_eq!(p.venue, Some(VenueId::E492));
        assert_eq!(p.token, Some(token));
        assert_eq!(p.leader, leader);
    }

    #[test]
    fn send_thread_tapes_dualpath_accept_bools() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let body = send.split("let gmgn").next().expect("send thread body");
        assert!(
            body.contains("dual_path"),
            "send thread must tape a DualPath row"
        );
        assert!(
            body.contains("exec_ok") && body.contains("sequencer_ok"),
            "send thread must record both accept bools"
        );
        assert!(
            body.contains("io.tape"),
            "send thread must append DualPath to the tape through IoSink"
        );
        assert!(
            body.contains("pending.venue") && body.contains("pending.token"),
            "DualPath must copy venue/token from the WouldFire hand-off"
        );
        assert!(
            body.contains("exec_err") && body.contains("sequencer_err"),
            "send thread must tape JSON-RPC reject strings"
        );
        assert!(
            body.contains("seq_peer"),
            "send thread must tape the sequencer peer IP"
        );
        assert!(
            body.contains("SendKind::Sell") && body.contains("apply_exit_result"),
            "send thread must DualPath sells and release on accept"
        );
        assert!(
            body.contains("our_exit") || body.contains("OurExit"),
            "send thread must tape OurExit"
        );
    }

    #[test]
    fn send_thread_posts_packed_sell_before_releasing_pair() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let body = send.split("let gmgn").next().expect("send thread body");
        assert!(
            body.contains("packed_sell") && body.contains("apply_packed_results"),
            "send thread must POST packed sell before releasing the pair"
        );
        assert!(
            body.contains("packed_sell_rx") && body.contains("from_secs(2)"),
            "packed sell arrives on the oneshot, not the next PendingSend"
        );
        let rx = body.find("packed_sell_rx").expect("packed_sell_rx");
        let rx_after = &body[rx..];
        let rx_end = rx_after
            .find("apply_packed_results")
            .expect("apply after rx");
        assert!(
            rx_after[..rx_end].contains("recv_timeout"),
            "send thread waits on packed_sell_rx, not send_rx"
        );
        assert!(
            !rx_after[..rx_end].contains("send_rx.recv"),
            "must not steal the next PendingSend as the sell"
        );
        let start = body.find("packed_sell").expect("packed_sell");
        let after = &body[start..];
        let end = after
            .find("apply_packed_results")
            .expect("apply_packed_results after packed_sell")
            + "apply_packed_results".len();
        assert!(
            !after[..end].contains("apply_send_result"),
            "packed buy must not commit via apply_send_result"
        );
    }

    #[test]
    fn packed_send_parks_pending_exit_on_the_sell_hash() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let packed = send.split("if packed {").nth(1).expect("packed arm");
        let packed_body = packed
            .split("heal_nonce(&send_wallet, &sender, pending.claim_index);")
            .next()
            .expect("packed end");
        assert!(
            packed_body.contains("row.pending_exit = Some(h)"),
            "packed sell must park pending_exit on the sell hash so the sidecar can receipt it"
        );
        assert!(
            packed_body.contains("row.pending_exit_close = true"),
            "packed sell is a close; the receipt must drop the row"
        );
    }

    #[test]
    fn send_thread_notes_recv_after_warm_or_post() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let body = send.split("let gmgn").next().expect("send thread body");
        assert!(
            body.contains("recv_after") || body.contains("last_recv_after"),
            "send thread must note whether recv followed warm or a prior POST"
        );
        assert!(
            body.contains("send_wait_ns"),
            "send thread must tape wait from hand_off to recv"
        );
        assert!(
            body.contains("warm_elapsed_ns") || body.contains("last_warm"),
            "send thread must tape last warm() duration"
        );
    }

    fn send_thread_body() -> &'static str {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        send.split("let gmgn").next().expect("send thread body")
    }

    #[test]
    fn send_thread_spins_after_arm() {
        let body = send_thread_body();
        assert!(body.contains("SendMsg::Arm"), "send thread must handle Arm");
        assert!(
            body.contains("SendMsg::Fire"),
            "fires arrive as SendMsg::Fire"
        );
        assert!(
            body.contains("try_recv") && body.contains("spin_loop"),
            "spin on try_recv after an arm"
        );
        assert!(
            body.contains("spin_deadline"),
            "spin is bounded by spin_deadline"
        );
        assert!(
            body.contains("warm_wait"),
            "idle warm on an absolute deadline, not reset by arms"
        );
        let arm = body.find("SendMsg::Arm").expect("arm arm");
        let post = body
            .find("submit")
            .or_else(|| body.find("post_raw"))
            .expect("submit or post_raw");
        assert!(arm < post, "Arm is matched before any submit");
        assert!(
            body.contains("\"spin\""),
            "recv_after must tape \"spin\" for fires caught while spinning"
        );
    }

    #[test]
    fn send_thread_submits_through_send_path() {
        let body = send_thread_body();
        assert!(
            body.contains("sender.submit"),
            "send thread must call SendPath::submit"
        );
        assert!(
            !body.contains("sender.post_raw"),
            "DualPath::post_raw stays inside SendPath, not the send thread"
        );
        assert!(body.contains("for_book") && body.contains("send_via"));
        let arm = body.find("SendMsg::Arm").expect("arm");
        let sub = body.find("submit").expect("submit");
        assert!(arm < sub);
    }

    #[test]
    fn worker_arms_send_thread_before_split_claimed() {
        let bin = include_str!("bin/mirror-detect.rs");
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        let arm = loop_body
            .find("hand_off_arm")
            .expect("worker arms the send thread");
        let split = loop_body.find("split_claimed").expect("split_claimed");
        assert!(
            arm < split,
            "arm before the claimed split so the wake overlaps detect"
        );
        assert!(
            loop_body.contains("should_arm"),
            "arming is gated by should_arm"
        );
        let t0 = loop_body.find("let t0 = Instant::now()").expect("t0");
        assert!(t0 < arm, "arm right after t0");
    }

    #[test]
    fn detect_and_fire_do_not_call_eth_block_number() {
        assert!(
            !include_str!("detect.rs").contains("eth_blockNumber"),
            "detect must not poll chain head"
        );
        assert!(
            !include_str!("fire.rs").contains("eth_blockNumber"),
            "fire must not poll chain head"
        );
        assert!(
            !include_str!("detect.rs").contains("eth_getBlockByNumber")
                && !include_str!("fire.rs").contains("eth_getBlockByNumber"),
            "baseFee poll stays off detect/fire"
        );
    }

    #[test]
    fn live_bin_stamps_feed_lag_from_head_cache() {
        let bin = include_str!("bin/mirror-detect.rs");
        assert!(
            bin.contains("poll_heads") || bin.contains("HeadCache"),
            "bin must poll heads off the fire path"
        );
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        assert!(
            !loop_body.contains("eth_blockNumber"),
            "detect recv loop must not RPC for head"
        );
        assert!(
            !loop_body.contains("eth_getBlockByNumber"),
            "detect recv loop must not RPC for baseFee"
        );
        assert!(
            !loop_body.contains("get_receipt") && !loop_body.contains("balance_of"),
            "detect recv loop must not reconcile fills"
        );
        let after = bin.split("let detect_ns").nth(1).expect("detect_ns");
        let before_census = after.split("if keep_census").next().expect("keep_census");
        assert!(
            before_census.contains("feed_lag") && before_census.contains("chain_head"),
            "WouldFire must get cached feed_lag / chain_head before keep_census"
        );
    }

    #[test]
    fn live_bin_stamps_queue_ns_on_would_fire_when_seconds_zero() {
        let bin = include_str!("bin/mirror-detect.rs");
        let after = bin.split("let detect_ns").nth(1).expect("detect_ns");
        let before_census = after.split("if keep_census").next().expect("keep_census");
        assert!(
            before_census.contains("queue_ns") && before_census.contains("WouldFire"),
            "WouldFire must get queue_ns/detect_ns before keep_census so --seconds 0 still tapes them"
        );
    }

    #[test]
    fn hand_off_false_when_channel_full() {
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        assert!(hand_off_send(
            &tx,
            0,
            vec![0x01],
            None,
            None,
            None,
            Address::ZERO,
            None,
        ));
        assert!(!hand_off_send(
            &tx,
            1,
            vec![0x02],
            None,
            None,
            None,
            Address::ZERO,
            None,
        ));
    }

    #[test]
    fn classify_nonce_too_low_commits_and_keeps_this_order() {
        let r = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some(
                "nonce too low: address 0x1111111111111111111111111111111111111111, tx: 96 state: 97"
                    .into(),
            ),
            sequencer_err: Some(
                "nonce too low: address 0x1111111111111111111111111111111111111111, tx: 96 state: 97"
                    .into(),
            ),
            ..DualResult::default()
        };
        assert_eq!(classify_send(&r), (NonceAction::Commit, OrderFate::Unknown));
        assert!(keep_buy_position(&r));
        assert!(!dualpath_undo_bag(&r));
        let (mut pool, idx) = seeded_busy_pool();
        assert!(!apply_send_result(&mut pool, idx, r));
        assert_eq!(pool.nonce(idx), 8);
        assert!(!pool.reserved(idx));
    }

    #[test]
    fn classify_already_known_is_this_tx_accepted() {
        let r = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("already known".into()),
            sequencer_err: Some("already known".into()),
            ..DualResult::default()
        };
        assert_eq!(
            classify_send(&r),
            (NonceAction::Commit, OrderFate::Accepted)
        );
        assert!(keep_buy_position(&r));
    }

    #[test]
    fn classify_timeout_keeps_the_buy() {
        let r = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("transport".into()),
            sequencer_err: Some("join".into()),
            ..DualResult::default()
        };
        assert_eq!(
            classify_send(&r),
            (NonceAction::Rollback, OrderFate::Unknown)
        );
        assert!(keep_buy_position(&r));
        let (mut pool, idx) = seeded_busy_pool();
        assert!(!apply_send_result(&mut pool, idx, r));
        assert_eq!(pool.nonce(idx), 7);
    }

    #[test]
    fn classify_insufficient_funds_rolls_back_and_drops() {
        let r = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("insufficient funds for gas * price + value".into()),
            sequencer_err: Some("insufficient funds for gas * price + value".into()),
            ..DualResult::default()
        };
        assert_eq!(
            classify_send(&r),
            (NonceAction::Rollback, OrderFate::Rejected)
        );
        assert!(!keep_buy_position(&r));
        assert!(dualpath_undo_bag(&r));
    }

    #[test]
    fn classify_does_not_treat_nonce_too_high_as_spent() {
        let r = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("nonce too high".into()),
            ..DualResult::default()
        };
        assert_eq!(
            classify_send(&r),
            (NonceAction::Rollback, OrderFate::Rejected)
        );
        assert!(!keep_buy_position(&r));
        assert!(dualpath_undo_bag(&r));
    }

    #[test]
    fn classify_max_fee_below_base_undoes_bag() {
        let r = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("max fee per gas less than block base fee".into()),
            sequencer_err: Some("max fee per gas less than block base fee".into()),
            ..DualResult::default()
        };
        assert_eq!(
            classify_send(&r),
            (NonceAction::Rollback, OrderFate::Rejected)
        );
        assert!(dualpath_undo_bag(&r));
        assert!(!keep_buy_position(&r));
    }

    #[test]
    fn classify_replacement_underpriced_commits() {
        let r = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("replacement transaction underpriced".into()),
            ..DualResult::default()
        };
        assert_eq!(classify_send(&r), (NonceAction::Commit, OrderFate::Unknown));
        assert!(keep_buy_position(&r));
        assert!(!dualpath_undo_bag(&r));
    }

    #[test]
    fn bump_if_behind_jumps_forward_only() {
        let (mut pool, idx) = seeded_busy_pool();
        pool.rollback(idx);
        assert!(!bump_if_behind(&mut pool, idx, 7));
        assert!(bump_if_behind(&mut pool, idx, 11));
        assert_eq!(pool.nonce(idx), 11);
        assert!(!bump_if_behind(&mut pool, idx, 10));
        assert_eq!(pool.nonce(idx), 11);
    }

    #[test]
    fn heal_nonce_never_holds_the_wallet_across_the_chain_read() {
        struct Probe {
            wallet: std::sync::Arc<SharedWallet>,
            answer: u64,
            saw_free: std::sync::atomic::AtomicBool,
        }
        impl NonceSource for Probe {
            fn pending_nonce(&self, _addr: Address) -> Option<u64> {
                let free = self.wallet.try_lock().is_ok();
                self.saw_free
                    .store(free, std::sync::atomic::Ordering::SeqCst);
                Some(self.answer)
            }
        }
        let (mut pool, idx) = seeded_busy_pool();
        pool.rollback(idx);
        let wallet = std::sync::Arc::new(Mutex::new(Some((pool, HashMap::new()))));
        let probe = Probe {
            wallet: std::sync::Arc::clone(&wallet),
            answer: 11,
            saw_free: std::sync::atomic::AtomicBool::new(false),
        };
        assert_eq!(heal_nonce(&wallet, &probe, idx), Some(true));
        assert!(
            probe.saw_free.load(std::sync::atomic::Ordering::SeqCst),
            "wallet mutex was held during the RPC"
        );
        assert_eq!(wallet.lock().unwrap().as_ref().unwrap().0.nonce(idx), 11);
    }

    #[test]
    fn heal_nonce_is_a_no_op_when_the_read_fails_or_reserved() {
        struct Dead;
        impl NonceSource for Dead {
            fn pending_nonce(&self, _addr: Address) -> Option<u64> {
                None
            }
        }
        struct Far;
        impl NonceSource for Far {
            fn pending_nonce(&self, _addr: Address) -> Option<u64> {
                Some(99)
            }
        }
        let (pool, idx) = seeded_busy_pool();
        let wallet: SharedWallet = Mutex::new(Some((pool, HashMap::new())));
        assert_eq!(heal_nonce(&wallet, &Dead, idx), None);
        assert_eq!(heal_nonce(&wallet, &Far, idx), Some(false));
        assert_eq!(wallet.lock().unwrap().as_ref().unwrap().0.nonce(idx), 7);
        let empty: SharedWallet = Mutex::new(None);
        assert_eq!(heal_nonce(&empty, &Far, 0), None);
    }

    #[test]
    fn send_thread_reads_chain_nonce_only_through_heal_nonce() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let body = send.split("let gmgn = GmgnVenue").next().expect("send end");
        assert!(
            !body.contains("pending_nonce("),
            "send thread must not call pending_nonce directly; it held the wallet across the RPC"
        );
        assert!(
            body.contains("heal_nonce("),
            "send thread must resync via heal_nonce (lock dropped across the read)"
        );
    }

    #[test]
    fn recv_loop_makes_no_syscalls() {
        let bin = include_str!("bin/mirror-detect.rs");
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        for needle in [
            "apply_control_file",
            "fs::metadata",
            "load_roster",
            "state.save(",
            "write_tape_jsonl",
            ".flush()",
            "read_to_string",
            "burns.save",
            "Burns::save",
            "fs::write",
        ] {
            assert!(
                !loop_body.contains(needle),
                "recv loop must not touch a file: {needle}"
            );
        }
        assert!(
            loop_body.contains("io.tape") || loop_body.contains("io.tape_all"),
            "recv loop tapes through IoSink"
        );
        assert!(
            loop_body.contains("io.state("),
            "recv loop persists DeskState through IoSink"
        );
        assert!(
            loop_body.contains("control.get()"),
            "recv loop applies paused from ControlFlag"
        );
        assert!(
            loop_body.contains("get_patched"),
            "recv loop must apply patched_copy from the flag, not a file"
        );
        assert!(
            loop_body.contains("state.patched_copy"),
            "recv loop writes state.patched_copy from the flag"
        );
        assert!(
            !loop_body.contains("read_control_patched"),
            "recv loop must not open control.json for patched_copy"
        );
    }

    #[test]
    fn control_watcher_publishes_patched_copy() {
        let bin = include_str!("bin/mirror-detect.rs");
        let watcher = bin
            .split("fn spawn_control_watcher")
            .nth(1)
            .expect("watcher")
            .split("fn persist_book")
            .next()
            .expect("watcher end");
        assert!(
            watcher.contains("publish_patched(read_control_patched"),
            "watcher must publish patched_copy next to paused"
        );
    }

    #[test]
    fn bump_if_behind_skips_reserved() {
        let (mut pool, idx) = seeded_busy_pool();
        assert!(pool.reserved(idx));
        assert!(!bump_if_behind(&mut pool, idx, 99));
        assert_eq!(pool.nonce(idx), 7);
    }

    #[test]
    fn apply_exit_result_commits_on_nonce_too_low() {
        let (mut pool, idx) = seeded_busy_pool();
        assert!(apply_send_result(
            &mut pool,
            idx,
            DualResult {
                exec_ok: true,
                sequencer_ok: true,
                ..DualResult::default()
            }
        ));
        assert!(pool.reserve(idx).is_some());
        assert!(!apply_exit_result(
            &mut pool,
            idx,
            DualResult {
                exec_ok: false,
                sequencer_ok: false,
                exec_err: Some("nonce too low: tx: 8 state: 9".into()),
                sequencer_err: Some("nonce too low".into()),
                ..DualResult::default()
            }
        ));
        assert_eq!(pool.nonce(idx), 9);
        assert!(!pool.reserved(idx));
    }

    #[test]
    fn apply_send_result_commits_or_rolls_back() {
        let (mut pool, idx) = seeded_busy_pool();
        assert!(apply_send_result(
            &mut pool,
            idx,
            DualResult {
                exec_ok: true,
                sequencer_ok: false,
                ..DualResult::default()
            }
        ));
        assert_eq!(pool.nonce(idx), 8);
    }

    fn seeded_pair_pool() -> WalletPool {
        let mut pool = WalletPool::new(vec![Wallet::seeded(
            Address::repeat_byte(0x11),
            Address::repeat_byte(0x51),
            7,
            HashMap::from([(USDG, U256::from(1_000_000_000u64))]),
        )]);
        pool.claim_pair(USDG, U256::from(1)).unwrap();
        pool
    }

    #[test]
    fn apply_packed_buy_fail_rolls_pair() {
        let mut pool = seeded_pair_pool();
        let buy = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            ..DualResult::default()
        };
        let (b, s) = apply_packed_results(&mut pool, 0, &buy, None);
        assert!(!b && !s);
        assert_eq!(pool.nonce(0), 7);
        assert!(!pool.reserved(0));
    }

    #[test]
    fn apply_packed_sell_fail_keeps_buy_nonce() {
        let mut pool = seeded_pair_pool();
        let buy = DualResult {
            exec_ok: true,
            sequencer_ok: true,
            ..DualResult::default()
        };
        let sell = DualResult {
            exec_ok: false,
            sequencer_ok: false,
            ..DualResult::default()
        };
        let (b, s) = apply_packed_results(&mut pool, 0, &buy, Some(&sell));
        assert!(b && !s);
        assert_eq!(pool.nonce(0), 8);
        assert!(!pool.reserved(0));
    }

    #[test]
    fn apply_packed_both_ok_advances_two() {
        let mut pool = seeded_pair_pool();
        let ok = DualResult {
            exec_ok: true,
            sequencer_ok: true,
            ..DualResult::default()
        };
        let (b, s) = apply_packed_results(&mut pool, 0, &ok, Some(&ok));
        assert!(b && s);
        assert_eq!(pool.nonce(0), 9);
    }

    #[test]
    fn apply_packed_buy_hold_keeps_pair() {
        let mut pool = seeded_pair_pool();
        let ok = DualResult {
            exec_ok: true,
            sequencer_ok: true,
            ..DualResult::default()
        };
        assert!(apply_packed_buy_hold(&mut pool, 0, &ok));
        assert_eq!(pool.nonce(0), 8);
        assert!(pool.reserved(0));
        assert!(pool.claim_pair(USDG, U256::from(1)).is_none());
        pool.commit_held_sell(0);
        assert!(pool.claim_pair(USDG, U256::from(1)).is_some());
    }

    #[test]
    fn apply_exit_result_commits_and_releases() {
        let (mut pool, idx) = seeded_busy_pool();
        assert!(apply_send_result(
            &mut pool,
            idx,
            DualResult {
                exec_ok: true,
                sequencer_ok: true,
                ..DualResult::default()
            }
        ));
        assert!(pool.reserve(idx).is_some());
        assert!(apply_exit_result(
            &mut pool,
            idx,
            DualResult {
                exec_ok: true,
                sequencer_ok: false,
                ..DualResult::default()
            }
        ));
        assert_eq!(pool.nonce(idx), 9);
        assert!(pool.claim(USDG, U256::from(1)).is_some());
    }

    #[test]
    fn apply_exit_result_unreserves_on_reject() {
        let (mut pool, idx) = seeded_busy_pool();
        assert!(apply_send_result(
            &mut pool,
            idx,
            DualResult {
                exec_ok: true,
                sequencer_ok: true,
                ..DualResult::default()
            }
        ));
        assert!(pool.reserve(idx).is_some());
        assert!(!apply_exit_result(
            &mut pool,
            idx,
            DualResult {
                exec_ok: false,
                sequencer_ok: false,
                ..DualResult::default()
            }
        ));
        assert_eq!(pool.nonce(idx), 8);
        assert!(!pool.reserved(idx));
        assert!(pool.reserve(idx).is_some());
    }

    #[test]
    fn hand_off_exit_is_sell() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let sell = B256::repeat_byte(0xcd);
        let entry = B256::repeat_byte(0xab);
        assert!(hand_off_exit(
            &tx,
            0,
            vec![0x02],
            Some(sell),
            Some(VenueId::E492),
            Some(Address::repeat_byte(0x44)),
            Address::repeat_byte(0x55),
            Some(entry),
            true,
            alloy::primitives::U256::from(1),
        ));
        let SendMsg::Fire(p) = rx.try_recv().expect("queued") else {
            panic!("hand-off must queue a Fire");
        };
        assert_eq!(p.kind, SendKind::Sell { close: true });
        assert_eq!(p.our_hash, Some(sell));
        assert_eq!(p.entry_hash, Some(entry));
    }

    #[test]
    fn detect_worker_source_does_not_call_settle_send_in_recv_loop() {
        let bin = include_str!("bin/mirror-detect.rs");
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        assert!(
            !loop_body.contains("settle_send("),
            "detect recv loop must hand_off_send, not settle_send"
        );
        assert!(
            loop_body.contains("hand_off_send"),
            "detect recv loop must hand_off_send"
        );
    }

    #[test]
    fn send_thread_heals_nonce_and_does_not_drop_unknown_buys() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let body = send.split("let gmgn = GmgnVenue").next().expect("send end");
        assert!(
            body.contains("keep_buy_position"),
            "DualPath HTTP reject must not drop a buy that may have sequenced"
        );
        assert!(
            body.contains("heal_nonce"),
            "send thread must snap exec pending and jump local nonce forward"
        );
        assert!(
            !body.contains("Buy if ok == Some(false)"),
            "must not drop buys solely because both DualPath flags were false"
        );
        assert!(
            body.contains("dualpath_undo_bag"),
            "add/sell must undo inventory only when DualPath proved the raw cannot exist"
        );
        assert!(
            !body.contains(
                "SendKind::Add => {\n                                if ok != Some(true)"
            ),
            "must not clear pending add hashes on nonce too low"
        );
        assert!(
            body.contains("pending_exit"),
            "Unknown sell must stash the hash for the sidecar"
        );
        assert!(
            body.contains("apply_sell_dualpath_undo"),
            "sell DualPath unused must rewind via apply_sell_dualpath_undo"
        );
        assert!(
            body.contains("rejected_max_fee_wei = 0"),
            "accepted sell that is not dropped must clear the maxFee floor"
        );
    }

    /// D: the book moves on chain facts, not on the HTTP ack.
    #[test]
    fn book_moves_on_receipts_not_on_the_ack() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let body = send.split("let gmgn = GmgnVenue").next().expect("send end");
        // Every hash that may land is recorded with its signed nonce.
        assert!(
            body.contains("note_outstanding(") && body.contains("signed_nonce("),
            "send thread records outstanding {{hash, nonce, kind}} for anything that may land"
        );
        // An accepted sell is parked for the sidecar, never closed at the ack.
        let sell = body
            .split("SendKind::Sell { close } => {")
            .nth(1)
            .expect("sell arm")
            .split("_ => {}")
            .next()
            .unwrap();
        assert!(
            !sell.contains("drop_matching("),
            "send thread must not drop a position on a sell ack; the receipt closes it"
        );
        assert!(
            !sell.contains("pos.pending = None"),
            "send thread must not clear the sold marker on a sell ack"
        );
        assert!(
            sell.contains("pos.pending_exit = pending.our_hash"),
            "accepted and unknown sells both park the hash for the sidecar"
        );
        assert!(
            !sell.contains("ok == Some(true),"),
            "no OurExit row at the ack; the sidecar rows it on status 1"
        );
        // Sidecar: exit failure is rowed as what it was and re-fired at the floor.
        let side = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit_thread");
        assert!(
            side.contains("\"ExitRevert\"") && side.contains("\"NeverFilled\""),
            "sidecar distinguishes a status-0 exit from a superseded one"
        );
        assert!(
            side.contains("refire_exit(") && side.contains("sidecar_fire_exit("),
            "a failed exit is re-fired at the position floor, bounded by refire_exit"
        );
        assert!(
            side.contains("latest_nonce(") && side.contains("resolve_pending("),
            "NeverFilled comes from the mined nonce passing ours, not a timer"
        );
        assert!(
            !side.contains("|| !pos.outstanding.is_empty()"),
            "zombie outstanding must not skip GhostDrop/CatchUp/CatchDown"
        );
        assert!(
            side.contains("compact_outstanding(") && side.contains("catch_down_delta("),
            "sweep compacts zombies and CatchDowns short inventory"
        );
        assert!(
            bin.contains("prepare_sell(p, pending.amount()") && bin.contains("pending.min_out()"),
            "sidecar_fire_exit still signs the PendingExit amount at the row floor"
        );
        assert!(
            side.contains("book_dirty |= apply != FillApply::Wait")
                && side.contains("if book_dirty {"),
            "a receipt that moved the book saves it this pass, not at the next send"
        );
        assert!(
            side.contains("&& p.pending_exit.is_none()"),
            "timer heap must not re-sign a sell while one awaits its receipt"
        );
    }

    #[test]
    fn exit_sidecar_gates_maxfee_retry() {
        let bin = include_str!("bin/mirror-detect.rs");
        assert!(
            bin.contains("sell_quote_clears_reject"),
            "sidecar must gate DualPath sells on quoted vs rejected maxFee"
        );
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        assert!(
            !loop_body.contains("eth_getBlockByNumber"),
            "detect recv loop must not RPC for baseFee"
        );
    }

    #[test]
    fn exit_sidecar_reads_nonce_only_for_a_polled_hash() {
        let bin = include_str!("bin/mirror-detect.rs");
        let side = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit_thread");
        let gate = side
            .split("let mut latest_nonce: HashMap<usize, Option<u64>>")
            .nth(1)
            .expect("nonce map")
            .split("let mined = |pos: &Position|")
            .next()
            .expect("nonce gate");
        assert!(
            gate.contains("!nonce_read_needed(pos)"),
            "mined-nonce read is gated on a hash resolve_pending can use"
        );
        assert!(
            !gate.contains("pos.outstanding.is_empty() ||"),
            "an orphaned outstanding entry must not cost a nonce read per pass"
        );
        assert!(
            gate.contains("latest_nonce.contains_key(&pos.wallet_index)"),
            "still one read per wallet per pass"
        );
    }

    #[test]
    fn exit_sidecar_bounds_fast_inventory_polls() {
        let bin = include_str!("bin/mirror-detect.rs");
        let side = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit_thread");
        let inv = side
            .split("if is_funding_asset(pos.token) {")
            .nth(1)
            .expect("inventory loop")
            .split("rpc.balance_of(pos.token, pos.leader)")
            .next()
            .expect("before the leader read");
        assert!(
            inv.contains("fast_window_since(") && inv.contains("fast_inventory_open("),
            "fast leader-balance polling is a bounded window, not a flag that may never clear"
        );
        assert!(
            inv.contains("fast_since.remove(&key)"),
            "a resolved row leaves the window map so a later needs_raise reopens it"
        );
        assert!(
            side.contains("let mut fast_since: HashMap<(Address, Address)"),
            "window state keyed by (leader, token), carrying the received it was opened on"
        );
    }

    #[test]
    fn exit_sidecar_sweeps_bags_every_sixty_seconds_but_funds_every_fifteen() {
        let bin = include_str!("bin/mirror-detect.rs");
        let exit = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit_thread");
        let exit_body = exit
            .split("while let Some(batch) = drain(&rx)")
            .next()
            .expect("before recv");
        assert!(
            exit_body.contains("last_funding.elapsed() >= Duration::from_secs(15)"),
            "funding snapshot feeds eoa_wei_cached for the fire path; cadence unchanged"
        );
        assert!(
            exit_body.contains("last_sweep.elapsed() >= Duration::from_secs(60)"),
            "ghost/catch-up sweep and slow inventory read move to 60 s"
        );
        assert!(
            !exit_body.contains("let on_slow ="),
            "one flag no longer drives both cadences"
        );
        // Funding snapshot gated by funding_due only.
        let funding = exit_body
            .split("if funding_due {")
            .nth(1)
            .expect("funding block")
            .split("if sweep_due {")
            .next()
            .expect("funding block end");
        assert!(
            funding.contains("snapshot_funding") && funding.contains("write_funding_snapshot"),
            "snapshot_funding runs on funding_due"
        );
        // Sweep gated by sweep_due only, and still before last_funding is stamped.
        let sweep = exit_body
            .split("if sweep_due {")
            .nth(1)
            .expect("sweep block")
            .split("last_funding = Instant::now();")
            .next()
            .expect("sweep end");
        assert!(
            sweep.contains("let bags = exit_open.lock().unwrap().positions.clone();")
                && sweep.contains("sweep_pin(")
                && sweep.contains("confirm_ghost("),
            "the pinned ghost/catch-up sweep runs on sweep_due"
        );
        assert!(
            !sweep.contains("snapshot_funding"),
            "sweep block does not carry the funding snapshot"
        );
        assert!(
            exit_body.contains("if !need_fast && !sweep_due {"),
            "slow inventory read follows the sweep cadence"
        );
        assert!(
            exit_body.contains("let sweep_due = funding_dirty ||"),
            "a fill still triggers an immediate sweep, as before"
        );
    }

    #[test]
    fn live_bin_detects_per_frame_sequence() {
        let bin = include_str!("bin/mirror-detect.rs");
        assert!(
            !bin.contains("frames.last().and_then(|f| f.block_number)"),
            "must not use L1/batch-tail header as leader_block"
        );
        assert!(
            bin.contains("Some(*sequence)") || bin.contains("Some(f.sequence)"),
            "detect_txs must get this frame's sequence"
        );
    }

    #[test]
    fn live_bin_drains_the_inbox_and_keeps_the_newest_frames() {
        let bin = include_str!("bin/mirror-detect.rs");
        assert!(
            bin.contains("std::sync::mpsc::channel::<LiveMsg>()"),
            "reader must never drop: unbounded inbox, worker coalesces"
        );
        assert!(
            !bin.contains("sync_channel::<LiveMsg>"),
            "a bounded feed channel drops the newest block when full"
        );
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        assert!(
            loop_body.contains("keep_newest(") && loop_body.contains("split_newest("),
            "worker keeps the newest max_frames of the drained batch"
        );
        assert!(
            loop_body.contains("recover_router_bound("),
            "backlog frames still recover router-bound payloads so a leader sell is never missed"
        );
        assert!(
            loop_body.contains("tokens_traded(")
                && loop_body.contains("contested_after(")
                && loop_body.contains("unseen_blocks("),
            "lateness and contest are measured onto the row"
        );
        for gate in [
            "feed_off(",
            "feed_behind(",
            "backlog ||",
            "FeedBehind",
            "Contested",
        ] {
            assert!(
                !loop_body.contains(gate),
                "{gate}: no block-count, wall-clock, or contest gate on a buy; bursts and post-stall replays fire"
            );
        }
        assert!(
            !loop_body.contains("catchup"),
            "no catchup mode: every frame in the batch is decided the same way"
        );
        assert!(
            loop_body.contains("TapeRow::coalesced("),
            "coalescing is taped"
        );
        assert!(
            loop_body.contains("keep == 0 && !frames.is_empty()"),
            "an empty drained batch (no frames in the message) is not a Skip(Stale) row"
        );
    }

    /// Two sources race per block number; the first to deliver decides it.
    #[test]
    fn live_bin_races_exec_rpc_blocks_against_the_feed() {
        let bin = include_str!("bin/mirror-detect.rs");
        assert!(
            bin.contains("blocks::run_race(") || bin.contains("run_race("),
            "exec RPC block race thread exists"
        );
        assert!(
            bin.contains("blocks::client()"),
            "the race uses its own reqwest client, never DualPath's"
        );
        let race = bin.split("run_race(").nth(1).expect("run_race call");
        let race = race.split("});").next().unwrap_or(race);
        assert!(
            race.contains("heads") && race.contains("snapshot()"),
            "the race reads the exec head from the existing head poller, no extra eth_blockNumber"
        );
        // Reader publishes the newest sequence so the race only fetches unseen blocks.
        let reader = bin.split("async fn read_feed").nth(1).expect("read_feed");
        assert!(
            reader.contains("feed_hi") && reader.contains("fetch_max("),
            "reader publishes feed_hi for the race"
        );
        // Worker: dedupe by block number, RPC frames skip ECDSA, source on the row.
        let loop_body = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("worker loop");
        let loop_body = loop_body
            .split("stop.store(true")
            .next()
            .unwrap_or(loop_body);
        assert!(
            loop_body.contains("dedupe.admit("),
            "first source to deliver a block wins; the other copy is dropped"
        );
        assert!(
            loop_body.contains("f.recovered") || loop_body.contains(".recovered"),
            "RPC frames arrive recovered; no ECDSA is paid on them"
        );
        assert!(
            loop_body.contains("row.source = Some("),
            "every decided row says which source delivered its block"
        );
        // Liveness: the race thread must not keep the mailbox open after the reader dies.
        assert!(
            bin.contains("race_stop.store(true"),
            "race thread is stopped when the reader ends so the worker still sees disconnect"
        );
    }

    #[test]
    fn live_bin_has_timer_sidecar() {
        let bin = include_str!("bin/mirror-detect.rs");
        assert!(
            bin.contains("TimerHeap") && bin.contains("hand_off_exit"),
            "live bin must heap timer sells and hand_off_exit"
        );
        assert!(
            bin.contains("get_receipt") && bin.contains("parse_receipt"),
            "sidecar must reconcile receipts off the fire path"
        );
        assert!(
            bin.contains("pending_exit_after_fill"),
            "sidecar must apply a pre-fill mirror sell after MarkFill"
        );
        assert!(
            bin.contains("apply_add_outcome") && bin.contains("pending_fills"),
            "sidecar must apply add receipts after fill_known"
        );
        assert!(
            bin.contains("apply_pending_exit_outcome") && bin.contains("resolve_pending("),
            "sidecar must receipt every sell; NeverFilled only by mined-nonce supersession"
        );
        assert!(
            bin.contains("parse_inclusion"),
            "sell receipts are status-only; Transfer-to-swapper would miss a sell"
        );
        assert!(
            !bin.contains("if pos.exit_mode != ExitMode::Timer"),
            "sidecar must MarkFill every mode; Timer-only is the heap"
        );
        assert!(
            bin.contains("uses_timer_heap()"),
            "timer heap enrolls Timer and MirrorOrTimer via uses_timer_heap"
        );
        assert!(
            bin.contains("!heap.contains(p.leader, p.token)"),
            "timer heap is one job per bag"
        );
        assert!(
            bin.contains("wait.is_zero()") && bin.contains("Duration::from_millis(100)"),
            "re-queued due clock jobs floor wait at 100ms instead of spinning"
        );
        let enroll = bin
            .split("p.exit_mode.uses_timer_heap()")
            .nth(1)
            .expect("enroll")
            .split("} else if exit_armed")
            .next()
            .expect("enroll end");
        assert!(
            !enroll.contains("prepare_sell")
                && !enroll.contains("reserve(")
                && !enroll.contains("clock_sell"),
            "fill enroll must not park a nonce"
        );
        assert!(
            !bin.contains("resign_sell(") && !bin.contains("cap_below_base"),
            "no fee-cap re-sign of a parked dump"
        );
        let detect = include_str!("detect.rs");
        assert!(
            !detect.contains("clock_sell") && !detect.contains("ClockSell"),
            "leader-sell dump signs via prepare_sell; no parked bytes"
        );
        assert!(
            detect.contains("SkipReason::InFlight") && detect.contains("pos.claimed = true"),
            "Dump InFlight sets claimed so the sidecar retries"
        );
        assert!(
            !bin.contains("MirrorProportion") || bin.contains("uses_timer_heap()"),
            "proportion must not be a second enroll predicate"
        );
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        assert!(
            !loop_body.contains("TimerHeap") && !loop_body.contains("pop_due"),
            "detect recv loop must not run the timer heap"
        );
        assert!(
            !loop_body.contains("pending_exit_after_fill") && !loop_body.contains("get_receipt"),
            "detect recv loop must not MarkFill or fire pending exits"
        );
        assert!(
            !loop_body.contains("catch_up_delta")
                && !loop_body.contains("catch_down_delta")
                && !loop_body.contains("is_ghost_row"),
            "detect recv loop must not catch-up, catch-down, or ghost-drop"
        );
        assert!(
            !loop_body.contains("raise_received"),
            "detect recv loop must not raise leader inventory"
        );
        assert!(
            !loop_body.contains("snapshot_funding"),
            "detect recv loop must not snapshot funding"
        );
    }

    #[test]
    fn recv_loop_try_sends_burns_and_sidecar_writes() {
        let bin = include_str!("bin/mirror-detect.rs");
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        assert!(
            loop_body.contains("burns_tx.try_send"),
            "queued signed buy must try_send burns off the wait path"
        );
        assert!(
            !loop_body.contains("burns.save") && !loop_body.contains("Burns::save"),
            "recv loop must not write burns.json"
        );
        assert!(
            bin.contains("drain_stale") && bin.contains("unreserve"),
            "sidecar must drop claimed clock jobs and unreserve this tick"
        );
    }

    #[test]
    fn send_thread_warms_idle_sockets() {
        let bin = include_str!("bin/mirror-detect.rs");
        assert!(
            bin.contains(concat!("sender.", "warm()")),
            "send thread must warm DualPath before the first WouldFire"
        );
        assert!(
            bin.contains("recv_timeout"),
            "send thread must ping on idle so the pool does not go cold"
        );
        assert!(
            bin.contains("warm_wait"),
            "idle warm must run on an absolute 15 s deadline even with an Arm every block"
        );
    }

    #[test]
    fn send_thread_pins_when_two_cpus() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let body = send.split("let gmgn").next().expect("send thread body");
        assert!(
            body.contains("pin_current_cpu") && body.contains("cpu_count() >= 2"),
            "send thread must pin CPU 1 on a 2+ core box"
        );
        let worker = bin
            .split("let worker = std::thread::spawn")
            .nth(1)
            .expect("worker");
        let head = worker.split("while let Some(batch)").next().expect("loop");
        assert!(
            head.contains("pin_current_cpu(0)"),
            "detect worker must pin CPU 0"
        );
    }

    #[test]
    fn send_rs_fire_path_spawns_are_helpers() {
        let src = include_str!("send.rs");
        let prod = src.split("#[cfg(test)]").next().expect("prod");
        assert!(
            !prod.contains("std::thread::spawn"),
            "send.rs fire path must use affinity::spawn_helper so children do not inherit CPU 1"
        );
        assert!(
            prod.contains("spawn_helper")
                && prod.contains("seq-exec-post")
                && prod.contains("seq-hedge-read"),
            "named helpers for exec POST and hedge read"
        );
    }

    #[test]
    fn cmd_live_isolates_helpers_on_cpu_three() {
        let bin = include_str!("bin/mirror-detect.rs");
        let live = bin.split("async fn cmd_live").nth(1).expect("cmd_live");
        let before_worker = live
            .split("let worker = std::thread::spawn")
            .next()
            .expect("worker");
        assert!(
            before_worker.contains("pin_current_cpu_set(&HELPER_CPUS)")
                || before_worker.contains("pin_helpers()"),
            "main thread must pin to HELPER_CPUS before the worker spawn"
        );
        assert!(
            before_worker.contains("ThreadPoolBuilder")
                && before_worker.contains("build_global")
                && before_worker.contains("saturating_sub(3)"),
            "rayon pool must be built on helper CPUs before first par_iter on the worker"
        );
        let live_arm = bin
            .split("\"live\" =>")
            .nth(1)
            .expect("live arm")
            .split("other =>")
            .next()
            .expect("until other");
        assert!(
            live_arm.contains("pin_helpers()")
                && !live_arm.contains("pin_current_cpu(2 + i.min(1))"),
            "tokio workers share CPU 3, not 2 (reader) or 0/1"
        );
    }

    #[test]
    fn sidecars_pin_helpers() {
        let bin = include_str!("bin/mirror-detect.rs");
        let heads = bin
            .split("std::thread::spawn(move || loop {")
            .nth(1)
            .expect("heads poller");
        let heads_body = heads.split("});").next().expect("heads body");
        assert!(
            heads_body.contains("pin_helpers()"),
            "heads poller must not sit on CPU 0/1"
        );
        let exit = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit");
        let exit_head = exit.split("let Some(rpc)").next().expect("exit start");
        assert!(
            exit_head.contains("pin_helpers()"),
            "exit sidecar must not sit on CPU 0/1"
        );
    }

    #[test]
    fn dash_and_sleeper_units_leave_cpu_zero_and_one() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let deploy = root.join("../deploy");
        let dash = std::fs::read_to_string(deploy.join("mirror-dash.service")).unwrap();
        let feed = std::fs::read_to_string(deploy.join("sleeper-feed.service")).unwrap();
        assert!(dash.contains("AllowedCPUs=2-3"));
        assert!(feed.contains("AllowedCPUs=2-3"));
    }

    #[test]
    fn live_bin_direct_is_the_only_feed_reader() {
        let bin = include_str!("bin/mirror-detect.rs");
        let after = bin
            .split("let mut handle = if let Some(")
            .nth(1)
            .expect("direct-only handle");
        let body = after.split("let reader_err").next().expect("reader_err");
        let direct_arm = body.split("} else {").next().expect("else");
        assert!(
            direct_arm.contains("kind_from_env") || direct_arm.contains("FeedReaderKind"),
            "Direct path must branch on MIRROR_FEED_READER"
        );
        assert!(
            direct_arm.contains("run_forever") || direct_arm.contains("read_blocking"),
            "default arm is the blocking reader"
        );
        assert!(
            bin.contains("read_direct_forever"),
            "tokio rollback path stays"
        );
        assert!(
            !direct_arm.contains("FrameSource::Feed"),
            "local relay must not be spawned when Direct is set"
        );
        assert!(
            body.contains("FrameSource::Feed"),
            "local relay remains the fallback when Direct is unset"
        );
        assert!(bin.contains("arrival_unix_ns"));
        assert!(bin.contains("t_first_byte_ns"));
    }

    #[test]
    fn exit_sidecar_snapshots_funding_off_the_send_thread() {
        let bin = include_str!("bin/mirror-detect.rs");
        let send = bin
            .split("let send_thread = std::thread::spawn")
            .nth(1)
            .expect("send_thread");
        let send_body = send.split("let gmgn = GmgnVenue").next().expect("send end");
        assert!(
            !send_body.contains("snapshot_funding"),
            "send thread must not block DualPath on funding snapshots"
        );
        let exit = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit_thread");
        let exit_body = exit
            .split("while let Some(batch) = drain(&rx)")
            .next()
            .expect("before recv");
        assert!(
            exit_body.contains("snapshot_funding") && exit_body.contains("write_funding_snapshot"),
            "exit sidecar writes balances.json from exec"
        );
        assert!(
            exit_body.contains("from_secs(15)"),
            "funding snapshot is idle, not per 100ms tick"
        );
        assert!(
            exit_body.contains("is_ghost_row") && exit_body.contains("GhostDrop"),
            "sidecar must drop book rows whose swapper balance is already 0"
        );
        assert!(
            exit_body.contains("catch_up_delta") && exit_body.contains("CatchUp"),
            "sidecar must AddFill when swapper holds more than the book remaining"
        );
        assert!(
            exit_body.contains("catch_down_delta") && exit_body.contains("CatchDown"),
            "sidecar must CatchDown when swapper holds less than the book remaining"
        );
        assert!(
            exit_body.contains("exit_inv") && exit_body.contains("exit_book"),
            "ghost persist must save shared inventory, not the sidecar's local book"
        );
        assert!(
            exit_body.contains("raise_received") && exit_body.contains("InvRaise"),
            "sidecar must raise leader remaining to chain on shared exit_inv"
        );
        assert!(
            exit_body.contains("balance_of(pos.token, pos.leader)"),
            "leader remaining uses leader balanceOf, not swapper"
        );
    }

    #[test]
    fn live_bin_venues_match_default_venues() {
        let bin = include_str!("bin/mirror-detect.rs");
        assert!(
            bin.contains("V2RouterVenue") && bin.contains("[&dyn Venue; 13]"),
            "live classify array must include V2Router plus PatchedVenue for sidecar sells"
        );
        assert!(
            bin.contains("&vault, &gmgn"),
            "Vault first in the live classify fold"
        );
        let needle = "&sigma, &ff49, &v2, &misc, &patched";
        let start = bin.find(needle).expect("live venues array");
        let arr = &bin[start..start + needle.len()];
        let v2 = arr.find("&v2").expect("v2 in live array");
        let misc = arr.find("&misc").expect("misc in live array");
        let patched = arr.find("&patched").expect("patched in live array");
        let ff49 = arr.find("&ff49").expect("ff49 in live array");
        assert!(
            ff49 < v2 && v2 < misc && misc < patched,
            "Ff49 before V2Router, V2Router before Misc, Patched last (sidecar encode_sell only)"
        );
        assert!(
            !bin.contains("| VenueId::V2Router =>"),
            "V2 sells must not fall through to Instant"
        );
        assert!(
            bin.contains("PatchedVenue"),
            "sidecar venue_of(Patched) must resolve"
        );
    }

    #[test]
    fn live_bin_recovers_one_frame_before_detect() {
        let bin = include_str!("bin/mirror-detect.rs");
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        assert!(
            !loop_body.contains("recovered_frames"),
            "must not recover the whole WS batch before firing"
        );
        assert!(
            loop_body.contains("split_claimed"),
            "live frames split claimed before ECDSA"
        );
        let ho = loop_body.find("hand_off_send").expect("hand_off");
        assert!(
            loop_body[..ho].contains("split_claimed"),
            "claimed split before hand_off"
        );
        let leftover = loop_body
            .rfind("recover_parallel")
            .expect("leftover recover");
        assert!(leftover > ho, "leftover recover_parallel after hand_off");
        let stamp = loop_body
            .find("detect_ns = t0.elapsed")
            .expect("detect_ns stamp");
        assert!(
            stamp < leftover,
            "detect_ns stamped before leftover recover"
        );
        assert!(
            loop_body.contains("hand_off_send"),
            "still hand_off after that frame's detect"
        );
    }

    #[test]
    fn leftover_detect_fires_and_hands_off_after_recover() {
        let bin = include_str!("bin/mirror-detect.rs");
        let worker = bin
            .split("while let Some(batch) = drain(&rx)")
            .nth(1)
            .expect("recv loop");
        let loop_body = worker.split("WorkerOut {").next().expect("loop end");
        let start = loop_body
            .find("for (f, ready, raw) in leftovers")
            .expect("leftover loop");
        let leftover = &loop_body[start..];
        let rec = leftover.find("recover_parallel").expect("leftover recover");
        let hook = leftover.find("FireHook").expect("leftover FireHook");
        let ho = leftover
            .find("hand_off_send")
            .expect("leftover hand_off_send");
        assert!(rec < hook, "recover leftover before FireHook");
        assert!(hook < ho, "FireHook before leftover hand_off_send");
        let detect = leftover.find("detect_txs(").expect("leftover detect_txs");
        let detect_args =
            &leftover[detect..leftover[detect..].find(';').expect("detect_txs ;") + detect];
        assert!(
            !detect_args.contains("None,"),
            "leftover detect_txs must not pass fire: None"
        );
        assert!(
            leftover.contains("delayed_packed_reason") && leftover.contains("fire_lane_a_dump"),
            "leftover-only frame must still scan delayed packed / lane-A"
        );
    }

    #[test]
    fn hand_off_packed_takes_oneshot_receiver() {
        let src = include_str!("live.rs");
        let start = src.find("pub fn hand_off_packed").expect("hand_off_packed");
        let body = &src[start..];
        let end = body
            .find("pub fn apply_packed_results")
            .expect("apply_packed_results");
        let body = &body[..end];
        assert!(body.contains("sell_rx: Receiver"));
        assert!(!body.contains("sell: Vec<u8>"));
    }

    fn meow_raw() -> Vec<u8> {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let call = Call {
            to: Address::repeat_byte(0x51),
            value: U256::ZERO,
            calldata: vec![0xab],
        };
        let raw = sign_call(&signer, 9, &call, 400_000, 1_019_902_500u128);
        assert_eq!(signed_max_fee_per_gas(&raw), Some(1_019_902_500));
        raw
    }

    fn meow_fee_err() -> DualResult {
        DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("max fee per gas less than block base fee".into()),
            sequencer_err: Some("max fee per gas less than block base fee".into()),
            ..DualResult::default()
        }
    }

    fn funds_err() -> DualResult {
        DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("insufficient funds for gas * price + value".into()),
            ..DualResult::default()
        }
    }

    fn claimed_dump(sold: u64) -> Position {
        Position {
            token: Address::repeat_byte(0x11),
            amount: U256::from(100),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorProportion,
            sold: U256::from(sold),
            carry: U256::ZERO,
            fill_known: true,
            claimed: true,
            pending: Some(Fraction {
                num: U256::from(sold),
                den: U256::from(1),
            }),
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
            rejected_max_fee_wei: 0,
        }
    }

    #[test]
    fn max_fee_below_base_is_not_other_unused() {
        assert!(max_fee_below_base(&meow_fee_err()));
        assert!(!max_fee_below_base(&funds_err()));
        assert!(max_fee_below_base(&DualResult {
            exec_ok: false,
            sequencer_ok: false,
            exec_err: Some("fee cap less than block base fee".into()),
            ..DualResult::default()
        }));
    }

    #[test]
    fn sell_quote_clears_reject_needs_strictly_higher_cap() {
        let rejected = 1_019_902_500u128;
        assert!(!sell_quote_clears_reject(rejected, None));
        assert!(!sell_quote_clears_reject(
            rejected,
            Some(quoted_max_fee_per_gas(906_580_000))
        ));
        assert!(sell_quote_clears_reject(
            rejected,
            Some(quoted_max_fee_per_gas(1_022_832_000))
        ));
        assert!(sell_quote_clears_reject(0, Some(FEE_FLOOR_WEI)));
        assert!(!sell_quote_clears_reject(0, None));
    }

    #[test]
    fn apply_sell_maxfee_undo_keeps_claimed_and_stores_cap() {
        let raw = meow_raw();
        let mut pos = claimed_dump(40);
        apply_sell_dualpath_undo(&mut pos, &meow_fee_err(), &raw);
        assert_eq!(pos.sold, U256::ZERO);
        assert!(pos.pending.is_none());
        assert!(pos.claimed);
        assert_eq!(pos.rejected_max_fee_wei, 1_019_902_500);
        assert!(pos.pending_exit.is_none());
    }

    #[test]
    fn apply_sell_funds_undo_unclaims() {
        let raw = meow_raw();
        let mut pos = claimed_dump(40);
        apply_sell_dualpath_undo(&mut pos, &funds_err(), &raw);
        assert!(!pos.claimed);
        assert_eq!(pos.rejected_max_fee_wei, 0);
        assert_eq!(pos.sold, U256::ZERO);
    }

    #[test]
    fn keep_buy_position_still_false_on_maxfee() {
        assert!(!keep_buy_position(&meow_fee_err()));
    }
}
