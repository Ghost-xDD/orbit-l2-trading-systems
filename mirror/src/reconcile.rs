use alloy::primitives::{Address, B256, U256};

use crate::cmd::{apply_cmd, EngineCmd};
use crate::inventory::InventoryBook;
use crate::types::{is_funding_asset, plausible_meme, ExitMode, OutKind, Outstanding, Position};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// keccak256("Transfer(address,address,uint256)")
pub const TRANSFER_TOPIC: &str =
    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FillOutcome {
    Pending,
    Filled { amount: U256 },
    NeedsBalance,
    Reverted,
    NeverFilled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillApply {
    Wait,
    Marked,
    Drop,
    AddFailed,
}

pub fn parse_eth_call_u256(body: &str) -> Option<U256> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return None;
    }
    parse_u256_hex(v.get("result")?.as_str()?)
}

pub fn parse_receipt(body: &str, token: Address, dests: &[Address]) -> FillOutcome {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return FillOutcome::Pending;
    };
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return FillOutcome::Pending;
    }
    match v.get("result") {
        None | Some(serde_json::Value::Null) => FillOutcome::Pending,
        Some(result) => match receipt_status(result) {
            Some(0) => FillOutcome::Reverted,
            Some(1) => {
                if token.is_zero() {
                    match first_meme_transfer(result, dests) {
                        Some((_, amount)) => FillOutcome::Filled { amount },
                        None => FillOutcome::NeedsBalance,
                    }
                } else {
                    // Last dest is the fire EOA when both are passed. A buy
                    // that delivers writes two transfers of the same bag
                    // (pool → swapper, swapper → EOA). Count the EOA leg.
                    let amount = sum_token_transfers(result, token, dests);
                    if amount.is_zero() {
                        FillOutcome::NeedsBalance
                    } else {
                        FillOutcome::Filled { amount }
                    }
                }
            }
            _ => FillOutcome::Pending,
        },
    }
}

/// First non-funding ERC20 `Transfer` to `dests`. PatchedCopy positions open
/// with `token = 0`; this is the buy-receipt name for the bag.
pub fn discovered_fill(body: &str, dests: &[Address]) -> Option<(Address, U256)> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return None;
    }
    let result = v.get("result")?;
    if result.is_null() {
        return None;
    }
    if receipt_status(result) != Some(1) {
        return None;
    }
    first_meme_transfer(result, dests)
}

/// `blockNumber` of a receipt body. `None` while the receipt is `null` or on error.
pub fn receipt_block(body: &str) -> Option<u64> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return None;
    }
    let raw = v.get("result")?.get("blockNumber")?;
    if let Some(n) = raw.as_u64() {
        return Some(n);
    }
    parse_u64_hex(raw.as_str()?)
}

/// Blocks behind the polled exec head the sweep pins its balance reads. A head
/// sampled 20 ms ago is often 1–3 blocks past the replica that answers the
/// `eth_call`; one second back is on every replica and still past any flatten.
pub const SWEEP_HEAD_LAG: u64 = 10;

/// The block a ghost / catch-up balance read is pinned to. Never below the
/// row's own `settled_block`: a stale head cannot pull the read to before our
/// fill. `None` when nothing is known yet (no head, no receipt): do not read.
pub fn sweep_pin(settled_block: Option<u64>, exec_head: u64) -> Option<u64> {
    let head = if exec_head == 0 {
        None
    } else {
        Some(exec_head.saturating_sub(SWEEP_HEAD_LAG))
    };
    match (settled_block, head) {
        (None, None) => None,
        (Some(s), None) => Some(s),
        (None, Some(h)) => Some(h),
        (Some(s), Some(h)) => Some(s.max(h)),
    }
}

/// Consecutive sweeps a row must read zero before it is dropped as a ghost.
pub const GHOST_CONFIRM: u32 = 2;

/// `true` only when `ghost` has held for `GHOST_CONFIRM` consecutive sweeps of
/// this row. Any non-ghost read (or a skipped read) resets the count.
pub fn confirm_ghost(
    seen: &mut HashMap<(Address, Address), u32>,
    key: (Address, Address),
    ghost: bool,
) -> bool {
    if !ghost {
        seen.remove(&key);
        return false;
    }
    let n = seen.entry(key).or_insert(0);
    *n += 1;
    if *n >= GHOST_CONFIRM {
        seen.remove(&key);
        true
    } else {
        false
    }
}

/// Status only. Sells transfer *out* of the swapper, so `parse_receipt` would
/// return `NeedsBalance` on a landed exit.
pub fn parse_inclusion(body: &str) -> FillOutcome {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return FillOutcome::Pending;
    };
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return FillOutcome::Pending;
    }
    match v.get("result") {
        None | Some(serde_json::Value::Null) => FillOutcome::Pending,
        Some(result) => match receipt_status(result) {
            Some(0) => FillOutcome::Reverted,
            Some(1) => FillOutcome::Filled { amount: U256::ZERO },
            _ => FillOutcome::Pending,
        },
    }
}

/// `latest_nonce` is the EOA's mined transaction count. A tx signed with
/// `tx_nonce` can be mined only while `latest_nonce == tx_nonce`; once latest is
/// past it the slot went to another tx and this hash can never land.
pub fn superseded(tx_nonce: u64, latest_nonce: u64) -> bool {
    latest_nonce > tx_nonce
}

/// A hash the sidecar still polls: entry while `!fill_known`, a pending add, or
/// the parked `pending_exit`. Anything else in `outstanding` is a zombie.
pub fn outstanding_is_live(pos: &Position, hash: B256) -> bool {
    (!pos.fill_known && pos.our_hash == Some(hash))
        || pos.pending_fills.contains(&hash)
        || pos.pending_exit == Some(hash)
}

pub fn has_live_outstanding(pos: &Position) -> bool {
    pos.outstanding
        .iter()
        .any(|o| outstanding_is_live(pos, o.hash))
}

/// Drop hashes no receipt branch polls. `true` if the vec changed.
pub fn compact_outstanding(pos: &mut Position) -> bool {
    let live: Vec<_> = pos
        .outstanding
        .iter()
        .copied()
        .filter(|o| outstanding_is_live(pos, o.hash))
        .collect();
    if live.len() == pos.outstanding.len() {
        return false;
    }
    pos.outstanding = live;
    true
}

/// The sidecar reads the wallet's mined nonce only to feed `resolve_pending`,
/// which runs inside the three receipt branches (entry while `!fill_known`,
/// each `pending_fills` hash, the `pending_exit` hash) and needs an
/// `Outstanding` record for that hash. An `outstanding` entry no branch polls
/// (an exit whose `pending_exit` slot was overwritten) cannot use the value,
/// so it must not cost a read.
pub fn nonce_read_needed(pos: &Position) -> bool {
    has_live_outstanding(pos)
}

/// How long after a leader buy the sidecar polls `balanceOf(token, leader)`
/// every pass to lift the notebook's `received` (seeded from `amount_out_min`)
/// to the real fill. After this the row waits for the sweep tick.
pub const FAST_INVENTORY_WINDOW: Duration = Duration::from_secs(5);

/// Start of the fast window for one leader/token row. `received` changing
/// means a new leader buy on an unresolved row: the window reopens. A resolved
/// row is dropped from the map by the caller, so a later `needs_raise` also
/// arrives here as `prev == None` and reopens.
pub fn fast_window_since(
    prev: Option<(U256, Instant)>,
    received: U256,
    now: Instant,
) -> (U256, Instant) {
    match prev {
        Some((seen, since)) if seen == received => (seen, since),
        _ => (received, now),
    }
}

pub fn fast_inventory_open(since: Instant, now: Instant) -> bool {
    now.duration_since(since) < FAST_INVENTORY_WINDOW
}

/// A `Pending` receipt becomes `NeverFilled` only on proof (supersession).
/// Anything else is returned as is. No record, no nonce read: keep waiting.
pub fn resolve_pending(
    outcome: FillOutcome,
    out: Option<&Outstanding>,
    latest_nonce: Option<u64>,
) -> FillOutcome {
    if outcome != FillOutcome::Pending {
        return outcome;
    }
    match (out, latest_nonce) {
        (Some(o), Some(latest)) if superseded(o.nonce, latest) => FillOutcome::NeverFilled,
        _ => FillOutcome::Pending,
    }
}

/// Consecutive sidecar passes on which supersession must hold before a hash is
/// `NeverFilled`. The nonce and the receipt are separate reads; behind a
/// balancer they can come from nodes at different heights. Three passes
/// (~300 ms) closes that window without being a give-up clock: a hash that is
/// merely late never trips it.
pub const NEVER_FILLED_CONFIRM: u32 = 3;

pub fn confirm_never(
    seen: &mut HashMap<B256, u32>,
    hash: B256,
    outcome: FillOutcome,
) -> FillOutcome {
    if outcome != FillOutcome::NeverFilled {
        seen.remove(&hash);
        return outcome;
    }
    let n = seen.entry(hash).or_insert(0);
    *n += 1;
    if *n >= NEVER_FILLED_CONFIRM {
        seen.remove(&hash);
        FillOutcome::NeverFilled
    } else {
        FillOutcome::Pending
    }
}

pub fn apply_outcome(
    pos: &mut Position,
    book: &mut InventoryBook,
    outcome: FillOutcome,
) -> FillApply {
    let apply = match outcome {
        FillOutcome::Pending | FillOutcome::NeedsBalance => FillApply::Wait,
        FillOutcome::Filled { amount } => {
            apply_cmd(pos, book, EngineCmd::MarkFill { amount });
            FillApply::Marked
        }
        FillOutcome::Reverted | FillOutcome::NeverFilled => FillApply::Drop,
    };
    if apply != FillApply::Wait {
        if let Some(h) = pos.our_hash {
            pos.settle_outstanding(h);
        }
    }
    apply
}

pub fn apply_add_outcome(
    pos: &mut Position,
    book: &mut InventoryBook,
    hash: B256,
    outcome: FillOutcome,
) -> FillApply {
    let apply = match outcome {
        FillOutcome::Pending | FillOutcome::NeedsBalance => FillApply::Wait,
        FillOutcome::Filled { amount } => {
            apply_cmd(pos, book, EngineCmd::AddFill { amount });
            pos.note_add_landed();
            pos.pending_fills.retain(|h| *h != hash);
            FillApply::Marked
        }
        FillOutcome::Reverted | FillOutcome::NeverFilled => {
            pos.pending_fills.retain(|h| *h != hash);
            FillApply::AddFailed
        }
    };
    if apply != FillApply::Wait {
        pos.settle_outstanding(hash);
    }
    apply
}

/// Exit receipts. `Filled` (status 1) is the only thing that makes a sale real;
/// status 0 or supersession rewinds `sold` so the bag is ours again and counts
/// toward the re-fire bound.
pub fn apply_pending_exit_outcome(pos: &mut Position, outcome: FillOutcome) -> FillApply {
    let apply = match outcome {
        FillOutcome::Pending | FillOutcome::NeedsBalance => FillApply::Wait,
        FillOutcome::Filled { .. } => {
            if pos.pending_tp {
                pos.tp_done = pos.tp_done.saturating_add(1);
            }
            pos.pending_tp = false;
            pos.pending = None;
            pos.exit_reverts = 0;
            FillApply::Marked
        }
        FillOutcome::Reverted | FillOutcome::NeverFilled => {
            if let Some(f) = pos.pending.take() {
                pos.sold = pos.sold.saturating_sub(f.num);
            }
            pos.pending_tp = false;
            pos.claimed = false;
            pos.pending_exit_close = false;
            pos.exit_reverts = pos.exit_reverts.saturating_add(1);
            FillApply::AddFailed
        }
    };
    if apply != FillApply::Wait {
        if let Some(h) = pos.pending_exit.take() {
            pos.settle_outstanding(h);
        }
    }
    apply
}

/// Consecutive failed exits after which the sidecar stops re-firing.
pub const MAX_EXIT_REFIRES: u32 = 3;

/// After an exit failed on chain, the sell to post again: the same amount at the
/// position's floor. A close, or a slice at or above what is left, is a dump.
/// `None` once the bound is hit or nothing is left.
pub fn refire_exit(pos: &Position, amount: U256, close: bool) -> Option<PendingExit> {
    if pos.exit_reverts >= MAX_EXIT_REFIRES {
        return None;
    }
    let remaining = pos.amount.saturating_sub(pos.sold);
    if remaining.is_zero() {
        return None;
    }
    if close || amount >= remaining {
        Some(PendingExit::Dump {
            amount: remaining,
            min_out: pos.exit_min_out,
        })
    } else {
        Some(PendingExit::Slice {
            amount,
            min_out: pos.exit_min_out,
        })
    }
}

/// The exit a settled `Outstanding` was for, if it was an exit.
pub fn exit_of(out: &Outstanding) -> Option<(U256, bool)> {
    match out.kind {
        OutKind::Exit { amount, close } => Some((amount, close)),
        OutKind::Entry | OutKind::Add => None,
    }
}

/// Pre-fill leader sell, applied once `MarkFill` lands. Not a fire-path action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingExit {
    Dump { amount: U256, min_out: U256 },
    Slice { amount: U256, min_out: U256 },
}

impl PendingExit {
    pub fn amount(&self) -> U256 {
        match *self {
            PendingExit::Dump { amount, .. } | PendingExit::Slice { amount, .. } => amount,
        }
    }

    pub fn min_out(&self) -> U256 {
        match *self {
            PendingExit::Dump { min_out, .. } | PendingExit::Slice { min_out, .. } => min_out,
        }
    }

    pub fn close(&self) -> bool {
        matches!(self, PendingExit::Dump { .. })
    }
}

/// Timer may give up on the hold clock. Mirror modes keep polling until a
/// receipt or revert — never drop because a clock rang.
pub fn try_balance_of(mode: ExitMode, hold_due: bool, outcome: &FillOutcome) -> bool {
    *outcome == FillOutcome::NeedsBalance
        || (*outcome == FillOutcome::Pending && mode.gives_up_fill_on_clock() && hold_due)
}

pub fn unfilled_is_never(mode: ExitMode, hold_due: bool, outcome: &FillOutcome) -> bool {
    match mode {
        ExitMode::Timer => {
            matches!(outcome, FillOutcome::NeedsBalance)
                || (*outcome == FillOutcome::Pending && hold_due)
        }
        ExitMode::MirrorSell
        | ExitMode::MirrorProportion
        | ExitMode::Packed
        | ExitMode::MirrorOrTimer => false,
    }
}

/// Laptop dump (or any flatten outside detect) left a book row that still claims remaining.
/// Sidecar-only. Not a fill. Never while the chain still owes this row an answer.
pub fn is_ghost_row(pos: &Position, swapper_balance: U256, reserved: bool) -> bool {
    pos.fill_known
        && !pos.amount.saturating_sub(pos.sold).is_zero()
        && pos.pending_exit.is_none()
        && pos.pending_fills.is_empty()
        && !has_live_outstanding(pos)
        && !reserved
        && !is_funding_asset(pos.token)
        && swapper_balance.is_zero()
}

/// Settled-row backstop: swapper holds more than the book remaining.
/// Inverse of `is_ghost_row`. Not a fill for in-flight adds.
pub fn catch_up_delta(pos: &Position, swapper_balance: U256, reserved: bool) -> Option<U256> {
    if !pos.fill_known
        || pos.pending_exit.is_some()
        || !pos.pending_fills.is_empty()
        || has_live_outstanding(pos)
        || reserved
        || is_funding_asset(pos.token)
    {
        return None;
    }
    let remaining = pos.amount.saturating_sub(pos.sold);
    if remaining.is_zero() {
        return None;
    }
    let extra = swapper_balance.saturating_sub(remaining);
    if extra.is_zero() {
        None
    } else {
        Some(extra)
    }
}

/// Settled-row backstop: swapper holds less than the book remaining.
/// Inverse of `catch_up_delta`. Zero is GhostDrop, not this.
pub fn catch_down_delta(pos: &Position, swapper_balance: U256, reserved: bool) -> Option<U256> {
    if !pos.fill_known
        || pos.pending_exit.is_some()
        || !pos.pending_fills.is_empty()
        || has_live_outstanding(pos)
        || reserved
        || is_funding_asset(pos.token)
    {
        return None;
    }
    let remaining = pos.amount.saturating_sub(pos.sold);
    if remaining.is_zero() || swapper_balance.is_zero() || swapper_balance >= remaining {
        None
    } else {
        Some(swapper_balance)
    }
}

/// After our fill is known: send a dump/fraction stored while `amount` was still 0,
/// or dump remaining after a claimed flatten once an add fill lands.
/// Returns `None` on Timer (heap owns that send) and after a Tier 0 sign that
/// did not claim the bag (`sold > 0` and not claimed).
pub fn pending_exit_after_fill(pos: &Position) -> Option<PendingExit> {
    if !pos.fill_known {
        return None;
    }
    let remaining = pos.amount.saturating_sub(pos.sold);
    if remaining.is_zero() {
        return None;
    }
    match pos.exit_mode {
        ExitMode::Timer => None,
        ExitMode::Packed => {
            // Packed sell was signed at fire. If it reverted, the bag is
            // still ours — dump via executeResolve now that the receipt named
            // the token. Do not dump while the first sell is in flight, and
            // stop at MAX_EXIT_REFIRES like every other re-fire: a bag the
            // swapper does not hold (packed-scan ghost) otherwise re-dumps
            // every pass until the ghost sweep — which the in-flight exit
            // itself blocks — can drop it. 1,735 reverted sells on one row.
            if pos.exit_reverts == 0
                || pos.exit_reverts >= MAX_EXIT_REFIRES
                || pos.token.is_zero()
                || pos.pending_exit.is_some()
            {
                None
            } else {
                Some(PendingExit::Dump {
                    amount: remaining,
                    min_out: pos.exit_min_out,
                })
            }
        }
        ExitMode::MirrorSell | ExitMode::MirrorProportion | ExitMode::MirrorOrTimer => {
            if pos.claimed {
                return Some(PendingExit::Dump {
                    amount: remaining,
                    min_out: pos.exit_min_out,
                });
            }
            if pos.exit_mode != ExitMode::MirrorProportion {
                return None;
            }
            if !pos.sold.is_zero() {
                return None;
            }
            let f = pos.pending?;
            let slice = if f.den.is_zero() || f.num >= f.den {
                remaining
            } else {
                remaining.saturating_mul(f.num) / f.den
            };
            if slice.is_zero() {
                None
            } else if slice >= remaining {
                Some(PendingExit::Dump {
                    amount: remaining,
                    min_out: pos.exit_min_out,
                })
            } else {
                Some(PendingExit::Slice {
                    amount: slice,
                    min_out: pos.exit_min_out,
                })
            }
        }
    }
}

fn receipt_status(result: &serde_json::Value) -> Option<u64> {
    let raw = result.get("status")?;
    if let Some(n) = raw.as_u64() {
        return Some(n);
    }
    let s = raw.as_str()?;
    parse_u64_hex(s)
}

fn transfer_to(log: &serde_json::Value, token: Address) -> Option<(Address, U256)> {
    let addr = log
        .get("address")
        .and_then(|a| a.as_str())
        .and_then(parse_address);
    if addr != Some(token) {
        return None;
    }
    let topics = match log.get("topics").and_then(|t| t.as_array()) {
        Some(t) if t.len() >= 3 => t,
        _ => return None,
    };
    if !eq_hex(topics[0].as_str().unwrap_or(""), TRANSFER_TOPIC) {
        return None;
    }
    let to = parse_topic_address(topics[2].as_str())?;
    let amt = log
        .get("data")
        .and_then(|d| d.as_str())
        .and_then(parse_u256_hex)?;
    Some((to, amt))
}

/// `dests` is `[swapper]` or `[swapper, eoa]`. When the fire EOA (the last
/// dest) received the token, that sum is the bag. The swapper hop in the same
/// receipt is the same tokens in transit, not a second fill.
fn sum_token_transfers(result: &serde_json::Value, token: Address, dests: &[Address]) -> U256 {
    let Some(logs) = result.get("logs").and_then(|l| l.as_array()) else {
        return U256::ZERO;
    };
    let prefer = (dests.len() >= 2).then(|| *dests.last().unwrap());
    let mut landed = U256::ZERO;
    let mut any = U256::ZERO;
    for log in logs {
        let Some((to, amt)) = transfer_to(log, token) else {
            continue;
        };
        if !dests.iter().any(|d| *d == to) {
            continue;
        }
        any = any.saturating_add(amt);
        if prefer == Some(to) {
            landed = landed.saturating_add(amt);
        }
    }
    if !landed.is_zero() {
        landed
    } else {
        any
    }
}

fn first_meme_transfer(result: &serde_json::Value, dests: &[Address]) -> Option<(Address, U256)> {
    let logs = result.get("logs")?.as_array()?;
    let prefer = (dests.len() >= 2).then(|| *dests.last().unwrap());
    let mut fallback = None;
    for log in logs {
        let Some(token) = log
            .get("address")
            .and_then(|a| a.as_str())
            .and_then(parse_address)
        else {
            continue;
        };
        if is_funding_asset(token) || !plausible_meme(token) {
            continue;
        }
        let topics = match log.get("topics").and_then(|t| t.as_array()) {
            Some(t) if t.len() >= 3 => t,
            _ => continue,
        };
        if !eq_hex(topics[0].as_str().unwrap_or(""), TRANSFER_TOPIC) {
            continue;
        }
        let Some(to) = parse_topic_address(topics[2].as_str()) else {
            continue;
        };
        if !dests.iter().any(|d| *d == to) {
            continue;
        }
        let Some(amt) = log
            .get("data")
            .and_then(|d| d.as_str())
            .and_then(parse_u256_hex)
        else {
            continue;
        };
        if amt.is_zero() {
            continue;
        }
        if prefer == Some(to) {
            return Some((token, amt));
        }
        if fallback.is_none() {
            fallback = Some((token, amt));
        }
    }
    fallback
}

fn parse_address(s: &str) -> Option<Address> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    if s.len() != 40 {
        return None;
    }
    let bytes = hex::decode(s).ok()?;
    (bytes.len() == 20).then(|| Address::from_slice(&bytes))
}

fn parse_topic_address(s: Option<&str>) -> Option<Address> {
    let s = s?.strip_prefix("0x").unwrap_or(s?);
    if s.len() != 64 {
        return None;
    }
    let bytes = hex::decode(s).ok()?;
    (bytes.len() == 32).then(|| Address::from_slice(&bytes[12..]))
}

fn parse_u64_hex(s: &str) -> Option<u64> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    u64::from_str_radix(s, 16).ok()
}

fn parse_u256_hex(s: &str) -> Option<U256> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    if s.is_empty() {
        return Some(U256::ZERO);
    }
    U256::from_str_radix(s, 16).ok()
}

fn eq_hex(a: &str, b: &str) -> bool {
    a.trim_start_matches("0x")
        .eq_ignore_ascii_case(b.trim_start_matches("0x"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ExitMode, Fraction, Route, VenueId, USDG};
    use alloy::primitives::{address, Address, B256, U256};

    const TOKEN: Address = Address::repeat_byte(0x11);
    const SWAPPER: Address = Address::repeat_byte(0x51);
    const EOA: Address = Address::repeat_byte(0x52);

    fn pos() -> Position {
        Position {
            token: TOKEN,
            amount: U256::ZERO,
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: false,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: Some(B256::repeat_byte(0xab)),
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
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
        }
    }

    fn transfer_log_of(token: Address, to: Address, amount: u64) -> serde_json::Value {
        let mut topic_to = format!("{:0>64}", hex::encode(to.as_slice()));
        topic_to.insert_str(0, "0x");
        serde_json::json!({
            "address": format!("{token:#x}"),
            "topics": [
                TRANSFER_TOPIC,
                "0x0000000000000000000000000000000000000000000000000000000000000001",
                topic_to,
            ],
            "data": format!("0x{:064x}", amount),
        })
    }

    fn transfer_log(to: Address, amount: u64) -> serde_json::Value {
        transfer_log_of(TOKEN, to, amount)
    }

    #[test]
    fn null_result_is_pending() {
        assert_eq!(
            parse_receipt(
                r#"{"jsonrpc":"2.0","id":1,"result":null}"#,
                TOKEN,
                &[SWAPPER]
            ),
            FillOutcome::Pending
        );
    }

    #[test]
    fn status_zero_is_reverted() {
        let body = serde_json::json!({
            "result": { "status": "0x0", "logs": [] }
        })
        .to_string();
        assert_eq!(
            parse_receipt(&body, TOKEN, &[SWAPPER]),
            FillOutcome::Reverted
        );
    }

    #[test]
    fn status_one_with_transfer_to_swapper_is_filled() {
        let body = serde_json::json!({
            "result": {
                "status": "0x1",
                "logs": [transfer_log(SWAPPER, 77)]
            }
        })
        .to_string();
        assert_eq!(
            parse_receipt(&body, TOKEN, &[SWAPPER, EOA]),
            FillOutcome::Filled {
                amount: U256::from(77)
            }
        );
    }

    #[test]
    fn delivered_fill_counts_the_eoa_leg_once() {
        let body = serde_json::json!({
            "result": {
                "status": "0x1",
                "logs": [transfer_log(SWAPPER, 77), transfer_log(EOA, 77)]
            }
        })
        .to_string();
        assert_eq!(
            parse_receipt(&body, TOKEN, &[SWAPPER, EOA]),
            FillOutcome::Filled {
                amount: U256::from(77)
            }
        );
    }

    #[test]
    fn status_one_without_matching_transfer_needs_balance() {
        let body = serde_json::json!({
            "result": { "status": "0x1", "logs": [] }
        })
        .to_string();
        assert_eq!(
            parse_receipt(&body, TOKEN, &[SWAPPER]),
            FillOutcome::NeedsBalance
        );
    }

    #[test]
    fn passthrough_receipt_discovers_meme_not_funding() {
        let meme = address!("7d6fad32bc892a28b7440ea735dd2d39c11c1e41");
        let body = serde_json::json!({
            "result": {
                "status": "0x1",
                "logs": [
                    transfer_log_of(crate::types::WETH, SWAPPER, 9),
                    transfer_log_of(meme, SWAPPER, 77),
                ]
            }
        })
        .to_string();
        assert_eq!(
            discovered_fill(&body, &[SWAPPER, EOA]),
            Some((meme, U256::from(77)))
        );
        assert_eq!(
            parse_receipt(&body, Address::ZERO, &[SWAPPER, EOA]),
            FillOutcome::Filled {
                amount: U256::from(77)
            }
        );
    }

    #[test]
    fn pending_exit_packed_dumps_after_resolve_revert() {
        let mut p = pos();
        p.exit_mode = ExitMode::Packed;
        p.amount = U256::from(50);
        p.fill_known = true;
        p.exit_reverts = 1;
        match pending_exit_after_fill(&p) {
            Some(PendingExit::Dump { amount, .. }) => assert_eq!(amount, U256::from(50)),
            other => panic!("{other:?}"),
        }
        p.token = Address::ZERO;
        assert_eq!(pending_exit_after_fill(&p), None);
        p.token = TOKEN;
        p.exit_reverts = 0;
        assert_eq!(pending_exit_after_fill(&p), None);
        // Bounded like refire_exit: a third revert ends the re-dump loop.
        p.exit_reverts = MAX_EXIT_REFIRES - 1;
        assert!(pending_exit_after_fill(&p).is_some());
        p.exit_reverts = MAX_EXIT_REFIRES;
        assert_eq!(pending_exit_after_fill(&p), None, "spinning ghost re-dump");
        p.exit_reverts = MAX_EXIT_REFIRES + 40;
        assert_eq!(pending_exit_after_fill(&p), None);
    }

    #[test]
    fn eth_call_decodes_u256() {
        assert_eq!(
            parse_eth_call_u256(
                r#"{"jsonrpc":"2.0","result":"0x00000000000000000000000000000000000000000000000000000000000000ff"}"#
            ),
            Some(U256::from(255))
        );
        assert_eq!(
            parse_eth_call_u256(r#"{"jsonrpc":"2.0","result":null}"#),
            None
        );
    }

    #[test]
    fn apply_filled_sets_amount_and_fill_known() {
        let mut p = pos();
        let mut book = InventoryBook::default();
        assert_eq!(
            apply_outcome(
                &mut p,
                &mut book,
                FillOutcome::Filled {
                    amount: U256::from(9)
                }
            ),
            FillApply::Marked
        );
        assert!(p.fill_known);
        assert_eq!(p.amount, U256::from(9));
    }

    #[test]
    fn apply_reverted_is_drop() {
        let mut p = pos();
        let mut book = InventoryBook::default();
        assert_eq!(
            apply_outcome(&mut p, &mut book, FillOutcome::Reverted),
            FillApply::Drop
        );
        assert!(!p.fill_known);
    }

    #[test]
    fn pending_exit_ignores_timer_after_fill() {
        let mut p = pos();
        p.amount = U256::from(50);
        p.fill_known = true;
        p.pending = Some(Fraction {
            num: U256::from(1),
            den: U256::from(1),
        });
        assert_eq!(pending_exit_after_fill(&p), None);
    }

    #[test]
    fn pending_exit_dumps_mirrorsell_claimed_pre_fill() {
        let mut p = pos();
        p.exit_mode = ExitMode::MirrorSell;
        p.amount = U256::from(50);
        p.fill_known = true;
        p.claimed = true;
        match pending_exit_after_fill(&p) {
            Some(PendingExit::Dump { amount, .. }) => assert_eq!(amount, U256::from(50)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pending_exit_dumps_mirror_or_timer_claimed_pre_fill() {
        let mut p = pos();
        p.exit_mode = ExitMode::MirrorOrTimer;
        p.amount = U256::from(50);
        p.fill_known = true;
        p.claimed = true;
        match pending_exit_after_fill(&p) {
            Some(PendingExit::Dump { amount, .. }) => assert_eq!(amount, U256::from(50)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pending_exit_mirror_or_timer_unclaimed_is_heap() {
        let mut p = pos();
        p.exit_mode = ExitMode::MirrorOrTimer;
        p.amount = U256::from(50);
        p.fill_known = true;
        assert_eq!(pending_exit_after_fill(&p), None);
    }

    #[test]
    fn mirror_or_timer_does_not_never_fill_on_hold_clock() {
        assert!(!unfilled_is_never(
            ExitMode::MirrorOrTimer,
            true,
            &FillOutcome::Pending
        ));
        assert!(!try_balance_of(
            ExitMode::MirrorOrTimer,
            true,
            &FillOutcome::Pending
        ));
    }

    #[test]
    fn pending_exit_applies_stored_fraction() {
        let mut p = pos();
        p.exit_mode = ExitMode::MirrorProportion;
        p.amount = U256::from(100);
        p.fill_known = true;
        p.pending = Some(Fraction {
            num: U256::from(20),
            den: U256::from(100),
        });
        match pending_exit_after_fill(&p) {
            Some(PendingExit::Slice { amount, .. }) => assert_eq!(amount, U256::from(20)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pending_exit_skips_after_tier0_sign() {
        let mut p = pos();
        p.exit_mode = ExitMode::MirrorProportion;
        p.amount = U256::from(100);
        p.fill_known = true;
        p.sold = U256::from(20);
        p.pending = Some(Fraction {
            num: U256::from(20),
            den: U256::from(1),
        });
        assert_eq!(pending_exit_after_fill(&p), None);
    }

    #[test]
    fn apply_add_filled_increments_and_clears_hash() {
        let mut p = pos();
        p.amount = U256::from(10);
        p.fill_known = true;
        let hash = B256::repeat_byte(0xcd);
        p.pending_fills.push(hash);
        let mut book = InventoryBook::default();
        assert_eq!(
            apply_add_outcome(
                &mut p,
                &mut book,
                hash,
                FillOutcome::Filled {
                    amount: U256::from(5)
                }
            ),
            FillApply::Marked
        );
        assert_eq!(p.amount, U256::from(15));
        assert!(p.fill_known);
        assert!(p.pending_fills.is_empty());
        assert_eq!(p.adds_landed, 1);
    }

    #[test]
    fn apply_add_reverted_keeps_bag() {
        let mut p = pos();
        p.amount = U256::from(10);
        p.fill_known = true;
        let hash = B256::repeat_byte(0xcd);
        p.pending_fills.push(hash);
        let mut book = InventoryBook::default();
        assert_eq!(
            apply_add_outcome(&mut p, &mut book, hash, FillOutcome::Reverted),
            FillApply::AddFailed
        );
        assert_eq!(p.amount, U256::from(10));
        assert!(p.fill_known);
        assert!(p.pending_fills.is_empty());
        assert_eq!(p.adds_landed, 0);
    }

    #[test]
    fn apply_add_reverted_does_not_bump_adds_landed() {
        let mut p = pos();
        p.adds_landed = 0;
        let hash = B256::repeat_byte(0xcd);
        p.pending_fills.push(hash);
        let mut book = InventoryBook::default();
        assert_eq!(
            apply_add_outcome(&mut p, &mut book, hash, FillOutcome::Reverted),
            FillApply::AddFailed
        );
        assert_eq!(p.adds_landed, 0);
    }

    #[test]
    fn catchup_addfill_does_not_bump_adds_landed() {
        let mut p = pos();
        p.amount = U256::from(10);
        p.adds_landed = 0;
        let mut book = InventoryBook::default();
        apply_cmd(
            &mut p,
            &mut book,
            EngineCmd::AddFill {
                amount: U256::from(5),
            },
        );
        assert_eq!(p.amount, U256::from(15));
        assert_eq!(p.adds_landed, 0);
    }

    #[test]
    fn adds_landed_deserializes_missing_as_zero() {
        let p = pos();
        let v = serde_json::to_value(&p).unwrap();
        let obj = v.as_object().unwrap();
        let mut slim = obj.clone();
        slim.remove("adds_landed");
        let got: crate::types::Position =
            serde_json::from_value(serde_json::Value::Object(slim)).unwrap();
        assert_eq!(got.adds_landed, 0);
    }

    #[test]
    fn apply_add_needs_balance_waits() {
        let mut p = pos();
        p.fill_known = true;
        let hash = B256::repeat_byte(0xcd);
        p.pending_fills.push(hash);
        let mut book = InventoryBook::default();
        assert_eq!(
            apply_add_outcome(&mut p, &mut book, hash, FillOutcome::NeedsBalance),
            FillApply::Wait
        );
        assert_eq!(p.pending_fills, vec![hash]);
    }

    #[test]
    fn pending_exit_dumps_claimed_remainder_after_sold() {
        let mut p = pos();
        p.exit_mode = ExitMode::MirrorProportion;
        p.amount = U256::from(15);
        p.fill_known = true;
        p.sold = U256::from(10);
        p.claimed = true;
        match pending_exit_after_fill(&p) {
            Some(PendingExit::Dump { amount, .. }) => assert_eq!(amount, U256::from(5)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mirror_does_not_never_fill_on_hold_clock() {
        assert!(!unfilled_is_never(
            ExitMode::MirrorProportion,
            true,
            &FillOutcome::Pending
        ));
        assert!(unfilled_is_never(
            ExitMode::Timer,
            true,
            &FillOutcome::Pending
        ));
    }

    // ---- D: outstanding, receipt-driven book, supersession by mined nonce ----

    fn outstanding(hash: B256, nonce: u64, kind: OutKind) -> Outstanding {
        Outstanding {
            hash,
            nonce,
            kind,
            since_secs: 0,
        }
    }

    #[test]
    fn superseded_is_mined_nonce_past_tx_nonce() {
        assert!(!superseded(5, 4));
        assert!(
            !superseded(5, 5),
            "nonce 5 can still be mined while latest is 5"
        );
        assert!(superseded(5, 6));
    }

    #[test]
    fn pending_resolves_to_never_filled_only_by_supersession() {
        let out = outstanding(B256::repeat_byte(0xab), 7, OutKind::Entry);
        // No mined-nonce read: wait.
        assert_eq!(
            resolve_pending(FillOutcome::Pending, Some(&out), None),
            FillOutcome::Pending
        );
        // Latest == our nonce: ours is the next slot, still landable.
        assert_eq!(
            resolve_pending(FillOutcome::Pending, Some(&out), Some(7)),
            FillOutcome::Pending
        );
        // Slot consumed by another tx and no receipt: it will never land.
        assert_eq!(
            resolve_pending(FillOutcome::Pending, Some(&out), Some(8)),
            FillOutcome::NeverFilled
        );
        // No outstanding record (legacy row): nothing to key on, keep polling.
        assert_eq!(
            resolve_pending(FillOutcome::Pending, None, Some(99)),
            FillOutcome::Pending
        );
        // A receipt always wins over the nonce read.
        assert_eq!(
            resolve_pending(FillOutcome::Reverted, Some(&out), Some(99)),
            FillOutcome::Reverted
        );
        assert_eq!(
            resolve_pending(
                FillOutcome::Filled {
                    amount: U256::from(3)
                },
                Some(&out),
                Some(99)
            ),
            FillOutcome::Filled {
                amount: U256::from(3)
            }
        );
    }

    #[test]
    fn never_filled_needs_consecutive_confirmation() {
        let mut seen = HashMap::new();
        let h = B256::repeat_byte(0x44);
        for _ in 1..NEVER_FILLED_CONFIRM {
            assert_eq!(
                confirm_never(&mut seen, h, FillOutcome::NeverFilled),
                FillOutcome::Pending
            );
        }
        assert_eq!(
            confirm_never(&mut seen, h, FillOutcome::NeverFilled),
            FillOutcome::NeverFilled
        );
        assert!(seen.is_empty(), "settled hash leaves no residue");
        // A receipt in between resets the count and passes through.
        confirm_never(&mut seen, h, FillOutcome::NeverFilled);
        assert_eq!(
            confirm_never(&mut seen, h, FillOutcome::Pending),
            FillOutcome::Pending
        );
        assert!(seen.is_empty());
        assert_eq!(
            confirm_never(&mut seen, h, FillOutcome::Reverted),
            FillOutcome::Reverted
        );
    }

    #[test]
    fn no_receipt_clock_anywhere() {
        let here = include_str!("reconcile.rs");
        let bin = include_str!("bin/mirror-detect.rs");
        let clock = concat!("RECEIPT_", "GIVE_UP");
        let give = concat!("give_up_", "pending");
        let wait = concat!("wait_or_", "give_up");
        for (name, src) in [("reconcile.rs", here), ("bin", bin)] {
            assert!(!src.contains(clock), "{name}: no give-up clock on receipts");
            assert!(!src.contains(give), "{name}: no give-up clock on receipts");
            assert!(!src.contains(wait), "{name}: no give-up clock on receipts");
        }
        assert!(
            bin.contains("latest_nonce(") && bin.contains("resolve_pending("),
            "sidecar decides NeverFilled by the mined nonce, not a clock"
        );
    }

    #[test]
    fn entry_outcome_settles_its_outstanding() {
        let mut p = pos();
        let h = p.our_hash.unwrap();
        p.note_outstanding(h, 3, OutKind::Entry, 0);
        let mut book = InventoryBook::default();
        apply_outcome(
            &mut p,
            &mut book,
            FillOutcome::Filled {
                amount: U256::from(9),
            },
        );
        assert!(p.outstanding.is_empty());

        let mut p = pos();
        p.note_outstanding(h, 3, OutKind::Entry, 0);
        assert_eq!(
            apply_outcome(&mut p, &mut book, FillOutcome::NeverFilled),
            FillApply::Drop
        );
        assert!(p.outstanding.is_empty());

        let mut p = pos();
        p.note_outstanding(h, 3, OutKind::Entry, 0);
        assert_eq!(
            apply_outcome(&mut p, &mut book, FillOutcome::Pending),
            FillApply::Wait
        );
        assert_eq!(p.outstanding.len(), 1, "pending keeps the record");
    }

    #[test]
    fn nonce_read_needed_false_for_orphaned_outstanding() {
        // A's book: fill_known, no pending_fills, no pending_exit, but stale
        // outstanding entries whose hashes nothing polls any more.
        let mut p = pos();
        p.fill_known = true;
        p.our_hash = Some(B256::repeat_byte(0x01));
        p.note_outstanding(
            B256::repeat_byte(0x77),
            1500,
            OutKind::Exit {
                amount: U256::from(5),
                close: false,
            },
            0,
        );
        p.note_outstanding(
            B256::repeat_byte(0x78),
            1501,
            OutKind::Exit {
                amount: U256::from(5),
                close: false,
            },
            0,
        );
        assert!(!nonce_read_needed(&p));
    }

    #[test]
    fn nonce_read_needed_false_with_nothing_outstanding() {
        let mut p = pos();
        p.fill_known = false;
        p.our_hash = Some(B256::repeat_byte(0x01));
        assert!(p.outstanding.is_empty());
        assert!(
            !nonce_read_needed(&p),
            "no Outstanding record means resolve_pending has nothing to supersede"
        );
    }

    #[test]
    fn nonce_read_needed_true_for_entry_awaiting_fill() {
        let mut p = pos();
        p.fill_known = false;
        p.our_hash = Some(B256::repeat_byte(0x01));
        p.note_outstanding(B256::repeat_byte(0x01), 1500, OutKind::Entry, 0);
        assert!(nonce_read_needed(&p));
    }

    #[test]
    fn nonce_read_needed_true_for_pending_add() {
        let mut p = pos();
        p.fill_known = true;
        p.pending_fills.push(B256::repeat_byte(0x02));
        p.note_outstanding(B256::repeat_byte(0x02), 1501, OutKind::Add, 0);
        assert!(nonce_read_needed(&p));
    }

    #[test]
    fn nonce_read_needed_true_for_pending_exit() {
        let mut p = pos();
        p.fill_known = true;
        p.pending_exit = Some(B256::repeat_byte(0x03));
        p.note_outstanding(
            B256::repeat_byte(0x03),
            1502,
            OutKind::Exit {
                amount: U256::from(5),
                close: true,
            },
            0,
        );
        assert!(nonce_read_needed(&p));
    }

    #[test]
    fn nonce_read_needed_ignores_filled_entry_hash() {
        // our_hash still in outstanding but fill_known: apply_outcome never
        // runs for it again, so the nonce read cannot be consumed.
        let mut p = pos();
        p.fill_known = true;
        p.our_hash = Some(B256::repeat_byte(0x01));
        p.note_outstanding(B256::repeat_byte(0x01), 1500, OutKind::Entry, 0);
        assert!(!nonce_read_needed(&p));
    }

    #[test]
    fn fast_window_opens_on_first_sight_and_holds_while_received_is_unchanged() {
        let t0 = Instant::now();
        let first = fast_window_since(None, U256::from(100), t0);
        assert_eq!(first, (U256::from(100), t0));
        let later = t0 + Duration::from_secs(3);
        let held = fast_window_since(Some(first), U256::from(100), later);
        assert_eq!(held, first, "same received: the window does not restart");
    }

    #[test]
    fn fast_window_reopens_when_received_moves() {
        let t0 = Instant::now();
        let first = fast_window_since(None, U256::from(100), t0);
        let later = t0 + Duration::from_secs(30);
        let reopened = fast_window_since(Some(first), U256::from(160), later);
        assert_eq!(
            reopened,
            (U256::from(160), later),
            "a new leader buy bumps received and reopens"
        );
    }

    #[test]
    fn fast_inventory_open_closes_at_the_window() {
        let t0 = Instant::now();
        assert!(fast_inventory_open(t0, t0));
        assert!(fast_inventory_open(
            t0,
            t0 + FAST_INVENTORY_WINDOW - Duration::from_millis(1)
        ));
        assert!(!fast_inventory_open(t0, t0 + FAST_INVENTORY_WINDOW));
        assert!(!fast_inventory_open(t0, t0 + Duration::from_secs(600)));
    }

    #[test]
    fn fast_inventory_window_is_five_seconds() {
        // Fills land N+1..N+3 (100–300 ms); 5 s covers a slow exec node and
        // the leader's first sell without polling the row forever.
        assert_eq!(FAST_INVENTORY_WINDOW, Duration::from_secs(5));
    }

    #[test]
    fn add_outcome_settles_its_outstanding() {
        let mut p = pos();
        p.fill_known = true;
        p.amount = U256::from(10);
        let h = B256::repeat_byte(0xcd);
        p.pending_fills.push(h);
        p.note_outstanding(h, 4, OutKind::Add, 0);
        let mut book = InventoryBook::default();
        assert_eq!(
            apply_add_outcome(&mut p, &mut book, h, FillOutcome::NeverFilled),
            FillApply::AddFailed
        );
        assert!(p.outstanding.is_empty());
        assert!(p.pending_fills.is_empty());
        assert_eq!(p.amount, U256::from(10));
    }

    #[test]
    fn exit_outcome_settles_outstanding_and_counts_reverts() {
        let mut p = pos();
        p.amount = U256::from(10);
        p.sold = U256::from(4);
        p.fill_known = true;
        p.pending = Some(Fraction {
            num: U256::from(4),
            den: U256::from(1),
        });
        let h = B256::repeat_byte(0xee);
        p.pending_exit = Some(h);
        p.note_outstanding(
            h,
            5,
            OutKind::Exit {
                amount: U256::from(4),
                close: false,
            },
            0,
        );
        assert_eq!(
            apply_pending_exit_outcome(&mut p, FillOutcome::Reverted),
            FillApply::AddFailed
        );
        assert!(p.outstanding.is_empty());
        assert_eq!(p.sold, U256::ZERO, "the sale never happened");
        assert_eq!(p.exit_reverts, 1);

        // Landed exit resets the counter.
        p.pending_exit = Some(h);
        p.sold = U256::from(4);
        p.note_outstanding(
            h,
            6,
            OutKind::Exit {
                amount: U256::from(4),
                close: false,
            },
            0,
        );
        assert_eq!(
            apply_pending_exit_outcome(&mut p, FillOutcome::Filled { amount: U256::ZERO }),
            FillApply::Marked
        );
        assert!(p.outstanding.is_empty());
        assert_eq!(p.exit_reverts, 0);
        assert_eq!(p.sold, U256::from(4));
    }

    #[test]
    fn exit_refire_is_at_floor_and_bounded() {
        let mut p = pos();
        p.fill_known = true;
        p.amount = U256::from(10);
        p.sold = U256::from(2);
        p.exit_min_out = U256::from(1);
        // Slice that reverted: re-fire the same slice at the floor.
        assert_eq!(
            refire_exit(&p, U256::from(3), false),
            Some(PendingExit::Slice {
                amount: U256::from(3),
                min_out: U256::from(1),
            })
        );
        // A close (dump) re-fires everything left.
        assert_eq!(
            refire_exit(&p, U256::from(3), true),
            Some(PendingExit::Dump {
                amount: U256::from(8),
                min_out: U256::from(1),
            })
        );
        // A slice at or above remaining is a dump.
        assert_eq!(
            refire_exit(&p, U256::from(8), false),
            Some(PendingExit::Dump {
                amount: U256::from(8),
                min_out: U256::from(1),
            })
        );
        // Nothing left: nothing to fire.
        p.sold = U256::from(10);
        assert_eq!(refire_exit(&p, U256::from(3), true), None);
        // Persistent revert: stop after MAX_EXIT_REFIRES so gas is bounded.
        p.sold = U256::from(2);
        p.exit_reverts = MAX_EXIT_REFIRES;
        assert_eq!(refire_exit(&p, U256::from(3), false), None);
        p.exit_reverts = MAX_EXIT_REFIRES - 1;
        assert!(refire_exit(&p, U256::from(3), false).is_some());
    }

    #[test]
    fn zombie_entry_does_not_block_ghost_or_catch_up() {
        let mut p = ghost_pos();
        p.note_outstanding(B256::repeat_byte(0x77), 9, OutKind::Entry, 0);
        assert!(!has_live_outstanding(&p));
        assert!(is_ghost_row(&p, U256::ZERO, false));
        assert_eq!(
            catch_up_delta(&p, U256::from(50), false),
            Some(U256::from(40))
        );
    }

    #[test]
    fn live_pending_exit_still_blocks_ghost_and_catch_up() {
        let mut p = ghost_pos();
        let h = B256::repeat_byte(0xee);
        p.pending_exit = Some(h);
        p.note_outstanding(
            h,
            9,
            OutKind::Exit {
                amount: U256::from(10),
                close: true,
            },
            0,
        );
        assert!(has_live_outstanding(&p));
        assert!(!is_ghost_row(&p, U256::ZERO, false));
        assert_eq!(catch_up_delta(&p, U256::from(50), false), None);
    }

    #[test]
    fn live_pending_add_still_blocks_ghost_and_catch_up() {
        let mut p = ghost_pos();
        let h = B256::repeat_byte(0xad);
        p.pending_fills.push(h);
        p.note_outstanding(h, 9, OutKind::Add, 0);
        assert!(has_live_outstanding(&p));
        assert!(!is_ghost_row(&p, U256::ZERO, false));
        assert_eq!(catch_up_delta(&p, U256::from(50), false), None);
    }

    #[test]
    fn live_unfilled_entry_still_blocks() {
        let mut p = ghost_pos();
        p.fill_known = false;
        let h = B256::repeat_byte(0x01);
        p.our_hash = Some(h);
        p.note_outstanding(h, 9, OutKind::Entry, 0);
        assert!(has_live_outstanding(&p));
        assert!(!is_ghost_row(&p, U256::ZERO, false));
        assert_eq!(catch_up_delta(&p, U256::from(50), false), None);
    }

    #[test]
    fn compact_outstanding_drops_zombies_keeps_live() {
        let mut p = ghost_pos();
        let live = B256::repeat_byte(0x02);
        p.pending_fills.push(live);
        p.note_outstanding(B256::repeat_byte(0x77), 8, OutKind::Entry, 0);
        p.note_outstanding(live, 9, OutKind::Add, 0);
        assert!(compact_outstanding(&mut p));
        assert_eq!(p.outstanding.len(), 1);
        assert_eq!(p.outstanding[0].hash, live);
        assert!(!compact_outstanding(&mut p));
    }

    // ---- pinned balance sweep ----

    #[test]
    fn receipt_block_reads_block_number() {
        let body = serde_json::json!({
            "result": { "status": "0x1", "blockNumber": "0x33e0d6c", "logs": [] }
        })
        .to_string();
        assert_eq!(receipt_block(&body), Some(0x33e0d6c));
        assert_eq!(receipt_block(r#"{"result":null}"#), None);
        assert_eq!(receipt_block(r#"{"error":{"code":-32000}}"#), None);
    }

    #[test]
    fn sweep_pin_is_never_below_settled_block() {
        // Fresh head, no receipts yet on the row: one second behind the head.
        assert_eq!(sweep_pin(None, 1_000), Some(1_000 - SWEEP_HEAD_LAG));
        // Head behind our fill (lagging poller): the fill block wins.
        assert_eq!(sweep_pin(Some(1_500), 1_000), Some(1_500));
        // Head well past our fill: the head (less lag) wins, so a flatten
        // after the fill is still seen.
        assert_eq!(sweep_pin(Some(500), 1_000), Some(990));
        // No head yet, but a receipt: pin to the receipt.
        assert_eq!(sweep_pin(Some(7), 0), Some(7));
        // Nothing known: no read.
        assert_eq!(sweep_pin(None, 0), None);
    }

    #[test]
    fn ghost_drop_needs_consecutive_zero_reads() {
        let mut seen = HashMap::new();
        let key = (Address::repeat_byte(0xaa), TOKEN);
        for _ in 1..GHOST_CONFIRM {
            assert!(!confirm_ghost(&mut seen, key, true));
        }
        assert!(confirm_ghost(&mut seen, key, true));
        assert!(seen.is_empty());
        // A non-zero read in between resets the count.
        assert!(!confirm_ghost(&mut seen, key, true));
        assert!(!confirm_ghost(&mut seen, key, false));
        assert!(seen.is_empty());
        assert!(!confirm_ghost(&mut seen, key, true));
    }

    #[test]
    fn note_settled_only_moves_forward() {
        let mut p = pos();
        p.note_settled(None);
        assert_eq!(p.settled_block, None);
        p.note_settled(Some(100));
        p.note_settled(Some(90));
        assert_eq!(p.settled_block, Some(100));
        p.note_settled(Some(120));
        assert_eq!(p.settled_block, Some(120));
    }

    #[test]
    fn sweep_reads_are_pinned_and_ghost_is_confirmed() {
        let bin = include_str!("bin/mirror-detect.rs");
        let sweep = bin
            .split("let bags = exit_open.lock().unwrap().positions.clone();")
            .nth(1)
            .expect("sweep");
        let sweep = sweep
            .split("last_funding = Instant::now();")
            .next()
            .unwrap();
        assert!(
            !sweep.contains("rpc.balance_of(pos.token, swapper)"),
            "no `latest` balance read decides a ghost, catch-up, or catch-down"
        );
        assert!(
            sweep.contains("sweep_pin(") && sweep.contains("balance_of_at("),
            "sweep pins its read at max(settled_block, head - lag)"
        );
        assert!(
            sweep.contains("confirm_ghost("),
            "GhostDrop needs the zero on consecutive sweeps"
        );
        assert!(
            !sweep.contains("|| !pos.outstanding.is_empty()"),
            "do not skip the sweep because outstanding is nonempty"
        );
        assert!(
            sweep.contains("compact_outstanding(")
                && sweep.contains("catch_down_delta(")
                && sweep.contains("\"CatchDown\""),
            "compact then CatchDown on the pinned read"
        );
        let side = bin
            .split("let exit_thread = std::thread::spawn")
            .nth(1)
            .expect("exit_thread");
        assert!(
            side.matches("note_settled(").count() >= 3,
            "every applied receipt (entry, add, exit) records its block on the row"
        );
    }

    #[test]
    fn note_outstanding_is_idempotent_per_hash() {
        let mut p = pos();
        let h = B256::repeat_byte(0x33);
        p.note_outstanding(h, 1, OutKind::Entry, 0);
        p.note_outstanding(h, 1, OutKind::Entry, 0);
        assert_eq!(p.outstanding.len(), 1);
        assert_eq!(p.outstanding_for(h).map(|o| o.nonce), Some(1));
        assert_eq!(
            p.settle_outstanding(h).map(|o| o.kind),
            Some(OutKind::Entry)
        );
        assert!(p.settle_outstanding(h).is_none());
    }

    #[test]
    fn parse_inclusion_status_one_is_filled_without_transfers() {
        let body = serde_json::json!({
            "result": { "status": "0x1", "logs": [] }
        })
        .to_string();
        assert_eq!(
            parse_inclusion(&body),
            FillOutcome::Filled { amount: U256::ZERO }
        );
    }

    #[test]
    fn apply_pending_exit_filled_keeps_sold() {
        let mut p = pos();
        p.amount = U256::from(10);
        p.sold = U256::from(10);
        p.pending = Some(Fraction {
            num: U256::from(10),
            den: U256::from(1),
        });
        p.pending_exit = Some(B256::repeat_byte(0xee));
        p.pending_exit_close = true;
        p.claimed = true;
        assert_eq!(
            apply_pending_exit_outcome(&mut p, FillOutcome::Filled { amount: U256::ZERO }),
            FillApply::Marked
        );
        assert_eq!(p.sold, U256::from(10));
        assert!(p.pending.is_none());
        assert!(p.pending_exit.is_none());
        assert!(p.pending_exit_close);
        assert!(p.claimed);
    }

    #[test]
    fn apply_pending_exit_never_filled_rewinds_sold() {
        let mut p = pos();
        p.amount = U256::from(10);
        p.sold = U256::from(10);
        p.pending = Some(Fraction {
            num: U256::from(10),
            den: U256::from(1),
        });
        p.pending_exit = Some(B256::repeat_byte(0xee));
        p.pending_exit_close = true;
        p.claimed = true;
        assert_eq!(
            apply_pending_exit_outcome(&mut p, FillOutcome::NeverFilled),
            FillApply::AddFailed
        );
        assert_eq!(p.sold, U256::ZERO);
        assert!(!p.claimed);
        assert!(p.pending_exit.is_none());
        assert!(!p.pending_exit_close);
    }

    #[test]
    fn filled_take_profit_advances_the_rung_and_a_leader_sell_does_not() {
        let mut tp = pos();
        tp.pending_tp = true;
        tp.sold = U256::from(25);
        tp.pending = Some(Fraction {
            num: U256::from(25),
            den: U256::from(1),
        });
        tp.pending_exit = Some(B256::repeat_byte(0xee));
        apply_pending_exit_outcome(&mut tp, FillOutcome::Filled { amount: U256::ZERO });
        assert_eq!(tp.tp_done, 1);
        assert!(!tp.pending_tp);
        assert_eq!(tp.sold, U256::from(25));

        let mut leader = pos();
        leader.pending_tp = false;
        leader.sold = U256::from(37);
        leader.pending = Some(Fraction {
            num: U256::from(37),
            den: U256::from(1),
        });
        leader.pending_exit = Some(B256::repeat_byte(0xef));
        apply_pending_exit_outcome(&mut leader, FillOutcome::Filled { amount: U256::ZERO });
        assert_eq!(leader.tp_done, 0);
    }

    #[test]
    fn reverted_take_profit_does_not_consume_the_rung() {
        let mut tp = pos();
        tp.amount = U256::from(100);
        tp.sold = U256::from(25);
        tp.pending_tp = true;
        tp.tp_done = 0;
        tp.pending = Some(Fraction {
            num: U256::from(25),
            den: U256::from(1),
        });
        tp.pending_exit = Some(B256::repeat_byte(0xee));
        apply_pending_exit_outcome(&mut tp, FillOutcome::Reverted);
        assert_eq!(tp.tp_done, 0);
        assert!(!tp.pending_tp);
        assert_eq!(tp.sold, U256::ZERO);
    }

    fn ghost_pos() -> Position {
        let mut p = pos();
        p.fill_known = true;
        p.amount = U256::from(10);
        p.sold = U256::ZERO;
        p
    }

    #[test]
    fn ghost_when_remaining_and_swapper_flat() {
        assert!(is_ghost_row(&ghost_pos(), U256::ZERO, false));
    }

    #[test]
    fn not_ghost_when_reserved() {
        assert!(!is_ghost_row(&ghost_pos(), U256::ZERO, true));
    }

    #[test]
    fn not_ghost_when_pending_exit() {
        let mut p = ghost_pos();
        p.pending_exit = Some(B256::repeat_byte(0xee));
        assert!(!is_ghost_row(&p, U256::ZERO, false));
    }

    #[test]
    fn not_ghost_when_pending_add() {
        let mut p = ghost_pos();
        p.pending_fills.push(B256::repeat_byte(0xad));
        assert!(!is_ghost_row(&p, U256::ZERO, false));
    }

    #[test]
    fn not_ghost_usdg() {
        let mut p = ghost_pos();
        p.token = USDG;
        assert!(!is_ghost_row(&p, U256::ZERO, false));
    }

    #[test]
    fn not_ghost_when_balance_positive() {
        assert!(!is_ghost_row(&ghost_pos(), U256::from(1), false));
    }

    #[test]
    fn catch_up_when_swapper_exceeds_remaining() {
        assert_eq!(
            catch_up_delta(&ghost_pos(), U256::from(15), false),
            Some(U256::from(5))
        );
    }

    #[test]
    fn catch_up_uses_remaining_not_amount() {
        let mut p = ghost_pos();
        p.amount = U256::from(20);
        p.sold = U256::from(10);
        assert_eq!(
            catch_up_delta(&p, U256::from(15), false),
            Some(U256::from(5))
        );
    }

    #[test]
    fn no_catch_up_when_equal_or_short() {
        assert_eq!(catch_up_delta(&ghost_pos(), U256::from(10), false), None);
        assert_eq!(catch_up_delta(&ghost_pos(), U256::ZERO, false), None);
        assert_eq!(catch_up_delta(&ghost_pos(), U256::from(9), false), None);
    }

    #[test]
    fn no_catch_up_when_reserved_pending_or_funding() {
        assert_eq!(catch_up_delta(&ghost_pos(), U256::from(15), true), None);
        let mut p = ghost_pos();
        p.pending_exit = Some(B256::repeat_byte(0xee));
        assert_eq!(catch_up_delta(&p, U256::from(15), false), None);
        p = ghost_pos();
        p.pending_fills.push(B256::repeat_byte(0xad));
        assert_eq!(catch_up_delta(&p, U256::from(15), false), None);
        p = ghost_pos();
        p.token = USDG;
        assert_eq!(catch_up_delta(&p, U256::from(15), false), None);
        p = ghost_pos();
        p.fill_known = false;
        assert_eq!(catch_up_delta(&p, U256::from(15), false), None);
    }

    #[test]
    fn ghost_and_catch_up_are_exclusive() {
        let p = ghost_pos();
        assert!(is_ghost_row(&p, U256::ZERO, false));
        assert_eq!(catch_up_delta(&p, U256::ZERO, false), None);
        assert!(!is_ghost_row(&p, U256::from(15), false));
        assert_eq!(
            catch_up_delta(&p, U256::from(15), false),
            Some(U256::from(5))
        );
    }

    #[test]
    fn catch_down_when_swapper_short_of_remaining() {
        assert_eq!(
            catch_down_delta(&ghost_pos(), U256::from(6), false),
            Some(U256::from(6))
        );
        let mut p = ghost_pos();
        let mut book = InventoryBook::default();
        apply_cmd(
            &mut p,
            &mut book,
            EngineCmd::CatchDown {
                have: U256::from(6),
            },
        );
        assert_eq!(p.amount, U256::from(6));
        assert_eq!(p.sold, U256::ZERO);
    }

    #[test]
    fn catch_down_uses_sold_plus_have() {
        let mut p = ghost_pos();
        p.amount = U256::from(14);
        p.sold = U256::from(4);
        assert_eq!(
            catch_down_delta(&p, U256::from(6), false),
            Some(U256::from(6))
        );
        let mut book = InventoryBook::default();
        apply_cmd(
            &mut p,
            &mut book,
            EngineCmd::CatchDown {
                have: U256::from(6),
            },
        );
        assert_eq!(p.amount, U256::from(10));
        assert_eq!(p.sold, U256::from(4));
    }

    #[test]
    fn no_catch_down_when_zero_equal_or_over() {
        assert_eq!(catch_down_delta(&ghost_pos(), U256::ZERO, false), None);
        assert_eq!(catch_down_delta(&ghost_pos(), U256::from(10), false), None);
        assert_eq!(catch_down_delta(&ghost_pos(), U256::from(15), false), None);
    }

    #[test]
    fn no_catch_down_when_reserved_pending_or_funding() {
        assert_eq!(catch_down_delta(&ghost_pos(), U256::from(6), true), None);
        let mut p = ghost_pos();
        p.pending_exit = Some(B256::repeat_byte(0xee));
        assert_eq!(catch_down_delta(&p, U256::from(6), false), None);
        p = ghost_pos();
        p.pending_fills.push(B256::repeat_byte(0xad));
        assert_eq!(catch_down_delta(&p, U256::from(6), false), None);
        p = ghost_pos();
        p.token = USDG;
        assert_eq!(catch_down_delta(&p, U256::from(6), false), None);
        p = ghost_pos();
        p.fill_known = false;
        assert_eq!(catch_down_delta(&p, U256::from(6), false), None);
        let mut live = ghost_pos();
        live.fill_known = false;
        let h = B256::repeat_byte(0x01);
        live.our_hash = Some(h);
        live.note_outstanding(h, 1, OutKind::Entry, 0);
        assert_eq!(catch_down_delta(&live, U256::from(6), false), None);
    }

    #[test]
    fn ghost_and_catch_down_are_exclusive() {
        let p = ghost_pos();
        assert!(is_ghost_row(&p, U256::ZERO, false));
        assert_eq!(catch_down_delta(&p, U256::ZERO, false), None);
        assert!(!is_ghost_row(&p, U256::from(6), false));
        assert_eq!(
            catch_down_delta(&p, U256::from(6), false),
            Some(U256::from(6))
        );
        assert_eq!(catch_up_delta(&p, U256::from(6), false), None);
    }

    #[test]
    fn zombie_entry_does_not_block_catch_down() {
        let mut p = ghost_pos();
        p.note_outstanding(B256::repeat_byte(0x77), 9, OutKind::Entry, 0);
        assert_eq!(
            catch_down_delta(&p, U256::from(6), false),
            Some(U256::from(6))
        );
    }

    #[test]
    fn fire_and_detect_do_not_parse_receipts() {
        for (name, src) in [
            ("fire.rs", include_str!("fire.rs")),
            ("detect.rs", include_str!("detect.rs")),
        ] {
            for needle in [
                concat!("eth_getTransaction", "Receipt"),
                concat!("eth_", "call"),
                "get_receipt",
            ] {
                assert!(!src.contains(needle), "{name} contains {needle}");
            }
            assert!(
                !src.contains("is_ghost_row")
                    && !src.contains("catch_up_delta")
                    && !src.contains("catch_down_delta")
                    && !src.contains("raise_received"),
                "{name} must not drop ghost rows, catch-up/catch-down fills, or raise inventory on the fire path"
            );
        }
    }
}
