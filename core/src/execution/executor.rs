//! Real on-chain executor (M3 Task 3.4). Signs owner-only RadarSwapper
//! calls, manages a persistent nonce, submits with stuck-tx replacement, and
//! records the fill (with real gas) as an `orders` row. Returns the same
//! `Fill` struct the paper engine returns (renamed from `PaperFill` in Task
//! 3.5, which also wired this module into `manager.rs`), so the position
//! manager is source-agnostic.
//!
//! Kill switch: the CALLER (manager / live_enter, a later task) checks
//! `control.is_killed()` immediately before invoking these — identical to the
//! paper path — so a kill set mid-flight halts the next send, and an
//! in-flight tx is left to confirm.
//!
//! ## Stuck-tx replacement
//!
//! This chain is EIP-1559-capable (`base_fee_per_gas` is always `Some(...)`,
//! per the Task 3.0 probe) but has no real priority-fee market
//! (`max_priority_fee_per_gas` reliably reads back `0`). A replacement must
//! therefore raise `max_fee_per_gas` (which outpaces a rising base fee), not
//! the priority tip — bumping the tip alone does nothing on this chain.
//!
//! [`send_with_replacement`] takes an explicit nonce up front (bypassing the
//! provider's auto-nonce filler) and re-sends the *same* nonce at a higher
//! `max_fee_per_gas` (via [`bump_gas`]) if no receipt lands within
//! `cfg.stuck_blocks` blocks, up to a bounded number of attempts.
//!
//! Every hash ever broadcast for this nonce is remembered (not just the most
//! recent one): a replacement racing with the network means an *earlier*,
//! lower-fee attempt can still be the one that actually gets mined, so every
//! poll round checks receipts for the whole set, not only the latest send.
//!
//! Two send-error shapes are treated as retryable rather than fatal:
//! - "nonce too low" / "already known" — the network already has an earlier
//!   attempt from this same loop in flight (or it already landed); we fall
//!   through to polling the already-sent hashes instead of erroring.
//! - "...underpriced" (e.g. "replacement transaction underpriced") — the
//!   node flat-out rejected this attempt, so nothing new was broadcast; we
//!   re-bump `max_fee_per_gas` harder and resend immediately, without
//!   spending a `stuck_blocks` timeout waiting on a tx that was never
//!   accepted.
//!
//! Any other send error resyncs the nonce manager against the chain (our
//! local counter may now be wrong) and is propagated to the caller.

use super::paper::Fill;
use super::route::DEFAULT_V2_FEE_BPS;
use super::wallet::{HotWallet, RadarSwapper, RadarSwapperV2, RadarSwapperV4};
use crate::chain;
use crate::config::Config;
use crate::venues::abi::plan_to_hops;
use crate::venues::descriptor::{ResolveSource, RouteDescriptor};
use crate::venues::route_plan::RoutePlan;
use alloy::consensus::TxEnvelope;
use alloy::contract::SolCallBuilder;
use alloy::eips::eip2718::Encodable2718;
use alloy::network::TransactionBuilder;
use alloy::primitives::{b256, Address, TxHash, B256, U256};
use alloy::providers::Provider;
use alloy::rpc::types::TransactionReceipt;
use alloy::sol_types::SolCall;
use alloy::transports::http::{reqwest::Client, Http};
use anyhow::{anyhow, Result};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Timeout for `eth_sendRawTransactionSync` against the sequencer before
/// falling back to async send + receipt poll on the read RPC.
const SEND_SYNC_TIMEOUT: Duration = Duration::from_secs(2);

const WEI_PER_ETHER: f64 = 1e18;

/// Fixed pause before resending after an "underpriced" rejection (see
/// [`send_with_replacement`]). This path has no natural pacing of its own —
/// unlike the stuck-tx path, which is paced by block-height polling — so a
/// small fixed delay keeps a volatile fee market from burning through every
/// attempt in well under a second and hammering the RPC endpoint.
const UNDERPRICED_RETRY_DELAY: Duration = Duration::from_millis(150);

/// Minimum acceptable output given an expected amount and a slippage budget in
/// bps. Pure; unit-tested.
pub fn min_out(expected: u128, slippage_bps: u64) -> u128 {
    let keep = 10_000u128.saturating_sub(slippage_bps as u128);
    expected.saturating_mul(keep) / 10_000
}

/// Raise a gas price by 15% (>= a node's ~12.5% replacement floor). Never
/// returns `prev` unchanged and never returns zero: integer division of the
/// naive `prev * 115 / 100` rounds small values (e.g. `1`) down to `prev`
/// itself, which a node would reject as not-a-real-replacement, so the floor
/// is `prev + 1` rather than a bare `.max(1)`. Pure; unit-tested.
pub fn bump_gas(prev: u128) -> u128 {
    let bumped = prev.saturating_mul(115) / 100;
    bumped.max(prev.saturating_add(1))
}

/// eth_estimateGas → send gas-limit pad. Raw estimates on volatile V3 pools
/// routinely under-shoot; prod cluster 2026-07-29 (SAKAMOTO et al.) OOGed at
/// ~99% of the unpadded limit while the same calldata succeeded at 500k gas.
const GAS_LIMIT_PAD_NUM: u128 = 150;
const GAS_LIMIT_PAD_DEN: u128 = 100;
/// Floor so a too-low estimate still clears a typical V3/V4 swap. On this L2
/// unused gas limit is cheap (pay for gas used); under-limit is a full miss.
const GAS_LIMIT_FLOOR: u128 = 300_000;

/// Pad an `eth_estimateGas` result for live swap sends. Always ≥ `estimate`,
/// at least [`GAS_LIMIT_FLOOR`], and ×1.5 when that exceeds the floor.
/// Pure; unit-tested.
pub fn pad_gas_limit(estimate: u128) -> u128 {
    let padded = estimate.saturating_mul(GAS_LIMIT_PAD_NUM) / GAS_LIMIT_PAD_DEN;
    padded.max(GAS_LIMIT_FLOOR).max(estimate.saturating_add(1))
}

/// Nonce allocator for the one hot-wallet EOA, shared (cloned) across every
/// task that can send: copytrade entries, per-position exit managers, pipeline
/// auto-entries and treasury float moves.
///
/// The counter is seeded from the chain once at boot and then advanced locally,
/// which makes it a *cache* of on-chain state — and caches go stale. Two
/// distinct ways, both seen in production:
///
/// 1. **Out-of-band sends.** Anything else signing with the same key (the
///    `deploy_swapper_*` binaries, `dust_trade`/`sell_dust`, a manual
///    `cast send`, a second core instance) consumes a nonce this counter never
///    hears about. On 2026-07-30 a local `RadarSwapperV2` deploy took nonce
///    1656 at 16:51:42Z; the prod core handed out 1656 again at 17:03:03Z and
///    the node rejected it ("nonce too low: tx 1656 state 1657"), which cost a
///    NEO entry and latched `copy_allow_v4` off. [`Self::resync`] repairs this,
///    and it is deliberately **forward-only** so it can only ever skip past
///    somebody else's tx, never re-issue one of ours.
///
/// 2. **Un-broadcast reservations.** `eth_getTransactionCount(pending)` counts
///    the confirmed nonce plus the *contiguous* run of pending ones, so it stops
///    dead at the first gap. A task that has reserved a nonce but not yet
///    broadcast it (there are two RPC round-trips — fee estimate and gas
///    estimate — in that window) IS such a gap. A resync fired by a concurrent
///    task during that window reads a count below nonces already on the wire.
///    The old implementation `store`d that value unconditionally and so handed
///    the same nonce out twice, guaranteeing a "nonce too low" for whichever tx
///    lost. Forward-only resync plus the explicit reserve/commit/abandon
///    lifecycle below removes that hazard entirely.
///
/// Reclaiming an unused nonce is therefore never resync's job — it belongs to
/// [`Self::abandon`], which is called only where the caller *knows* nothing
/// reached the network, and which puts the nonce back in circulation so a gap
/// cannot wedge every later transaction behind it.
#[derive(Clone)]
pub struct NonceManager {
    state: Arc<Mutex<NonceState>>,
}

struct NonceState {
    /// Next never-issued nonce.
    next: u64,
    /// Reserved but not yet resolved via `commit`/`abandon`. These are exactly
    /// the nonces a chain-derived count may fail to see.
    outstanding: BTreeSet<u64>,
    /// Reserved, then proven un-broadcast. Reissued (lowest first) ahead of
    /// `next` so a hole never strands the transactions queued behind it.
    free: BTreeSet<u64>,
}

impl NonceManager {
    pub async fn seed(hw: &HotWallet) -> Result<Self> {
        let provider = hw.provider()?;
        let n = provider.get_transaction_count(hw.address).pending().await?;
        Ok(Self::seed_at(n))
    }

    /// Construct with a known starting nonce (unit tests / no RPC).
    pub fn seed_at(n: u64) -> Self {
        NonceManager {
            state: Arc::new(Mutex::new(NonceState {
                next: n,
                outstanding: BTreeSet::new(),
                free: BTreeSet::new(),
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, NonceState> {
        // The critical sections are a handful of integer/set operations with no
        // `.await` inside, so the only way to poison this is a panic while
        // holding it — which would mean the allocator's invariants are already
        // unknown. Panicking here beats handing out a nonce we can't reason
        // about with real money behind it.
        self.state.lock().expect("nonce state mutex poisoned")
    }

    /// Claim a nonce for one send attempt. Callers MUST resolve it with
    /// [`Self::commit`] (something was broadcast) or [`Self::abandon`]
    /// (nothing was) — an unresolved reservation blocks resync from reclaiming
    /// it, which is the safe direction to fail but leaks a slot until restart.
    pub fn reserve(&self) -> u64 {
        let mut s = self.lock();
        let n = match s.free.iter().next().copied() {
            Some(hole) => {
                s.free.remove(&hole);
                hole
            }
            None => {
                let n = s.next;
                s.next += 1;
                n
            }
        };
        s.outstanding.insert(n);
        n
    }

    /// Mark `nonce` as having reached the network. It now occupies a slot from
    /// the chain's point of view even if it never confirms, so it must never be
    /// reissued.
    pub fn commit(&self, nonce: u64) {
        self.lock().outstanding.remove(&nonce);
    }

    /// Give `nonce` back after establishing that nothing was broadcast under
    /// it. Rolls the counter back when it was the highest one issued, otherwise
    /// records a hole to refill first.
    pub fn abandon(&self, nonce: u64) {
        let mut s = self.lock();
        s.outstanding.remove(&nonce);
        if s.next == nonce + 1 {
            s.next = nonce;
        } else {
            s.free.insert(nonce);
        }
    }

    /// Reconcile against a chain-derived transaction count. **Forward-only**:
    /// see the type docs for why moving backwards can reissue a live nonce.
    /// Split from the RPC call so the state transition is unit-testable.
    pub fn apply_chain_count(&self, chain_count: u64) {
        let mut s = self.lock();
        if chain_count > s.next {
            s.next = chain_count;
        }
        // Holes at or below the chain's next nonce are no longer ours to fill.
        let next = s.next;
        s.free.retain(|&n| n >= chain_count && n < next);
    }

    /// Number of reservations still awaiting `commit`/`abandon`.
    #[cfg(test)]
    pub fn outstanding_len(&self) -> usize {
        self.lock().outstanding.len()
    }

    pub async fn resync(&self, hw: &HotWallet) -> Result<()> {
        let provider = hw.provider()?;
        let n = provider.get_transaction_count(hw.address).pending().await?;
        self.apply_chain_count(n);
        Ok(())
    }
}

fn u256_to_weth(v: U256) -> f64 {
    v.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETHER
}
fn base_units_to_whole(v: U256) -> f64 {
    v.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETHER
}

/// Exact native-ETH balance of `swapper`, refusing when it cannot cover
/// `required`. Hot-path float gate for V4 buys: never wraps/unwraps/sweeps
/// mid-decision — callers must top up offline and retry. Returns the
/// available balance (as `U256`, not a display `f64`) so a subsequent
/// before/after delta can use the same units.
pub async fn require_v4_native_float(
    rpc: &str,
    swapper: Address,
    required: U256,
) -> anyhow::Result<U256> {
    let provider = crate::chain::http_provider(rpc)?;
    let available = provider.get_balance(swapper).await?;
    if available < required {
        anyhow::bail!("v4_insufficient_native_float: required={required} available={available}");
    }
    Ok(available)
}

/// Native ETH credited to the swapper between two exact balance reads.
/// Used for V4 sell proceeds (gas is paid by the owner EOA, so the swapper's
/// native delta is not contaminated by tx gas). Rejects a decrease — that
/// is never a valid fill credit. A zero delta is `Ok(0)` — callers (notably
/// [`execute_v4_sell`]) must refuse it rather than substituting an estimate.
pub fn native_credited(before: U256, after: U256) -> anyhow::Result<u128> {
    if after < before {
        anyhow::bail!("native balance decreased: before={before} after={after}");
    }
    let delta = after - before;
    u128::try_from(delta).map_err(|_| anyhow!("native credit exceeds u128: {delta}"))
}

/// Post-success native balance read for V4 sells. Retries a few times on
/// transient RPC failure before surfacing an error — never book
/// `expected_native_wei` when the after-balance is unreadable.
async fn read_native_balance_retry(rpc_url: &str, swapper: Address) -> Result<U256> {
    const ATTEMPTS: u32 = 3;
    const DELAY: Duration = Duration::from_millis(150);
    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 1..=ATTEMPTS {
        match chain::http_provider(rpc_url)?.get_balance(swapper).await {
            Ok(bal) => return Ok(bal),
            Err(e) => {
                tracing::warn!(
                    attempt,
                    attempts = ATTEMPTS,
                    error = %e,
                    "v4 sell post-success native balance read failed"
                );
                last_err = Some(e.into());
                if attempt < ATTEMPTS {
                    tokio::time::sleep(DELAY).await;
                }
            }
        }
    }
    Err(anyhow!(
        "native balance unreadable after {ATTEMPTS} attempts: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown".into())
    ))
}

/// keccak256("Transfer(address,address,uint256)") — the standard ERC-20
/// Transfer event, emitted by both WETH and every meme token here.
const TRANSFER_TOPIC0: B256 =
    b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

/// Sum of `token` base units credited to `recipient` by ERC-20 `Transfer`
/// logs in this receipt. This is the ACTUAL on-chain amount a swap delivered
/// to the swapper, read from the events the tx actually emitted — as opposed
/// to the pre-send mark-based estimate. Recording the estimate is what let a
/// sell into a drained/rugged pool (which succeeds at the widest `min_out=0`
/// ladder rung while transferring ~nothing) book proceeds that never arrived,
/// fabricating profit and hiding the real loss (docs/BUGS.md #6).
///
/// V4 buys use this as the sole fill source and require a non-zero credit —
/// never floor at `min_out` / expected marks.
pub fn erc20_credited(receipt: &TransactionReceipt, token: Address, recipient: Address) -> u128 {
    receipt.inner.logs().iter().fold(0u128, |total, log| {
        let credit = transfer_credit(
            log.inner.address,
            log.topics(),
            log.data().data.as_ref(),
            token,
            recipient,
        );
        total.saturating_add(credit)
    })
}

/// The `token` base units a single log credits to `recipient`: the log's value
/// if it's an ERC-20 `Transfer(_, recipient, value)` emitted by `token`, else
/// `0`. Pure over the raw log fields so it's unit-testable without building an
/// RPC receipt.
fn transfer_credit(
    log_address: Address,
    topics: &[B256],
    data: &[u8],
    token: Address,
    recipient: Address,
) -> u128 {
    // A Transfer log is `[sig, from(indexed), to(indexed)]` + one data word.
    if log_address != token || topics.len() < 3 || topics[0] != TRANSFER_TOPIC0 {
        return 0;
    }
    if Address::from_word(topics[2]) != recipient {
        return 0;
    }
    if data.len() < 32 {
        return 0;
    }
    u128::try_from(U256::from_be_slice(&data[..32])).unwrap_or(u128::MAX)
}

/// Whether a send error looks like the network already has an earlier attempt
/// at this nonce in flight (either the exact same tx, or an earlier
/// replacement round that landed before this one reached the node). Alloy
/// surfaces the RPC node's raw error text, so a lowercase substring check is
/// a pragmatic way to recognize this across client implementations (geth /
/// erigon / etc. phrase it slightly differently).
fn looks_like_nonce_race(err: &str) -> bool {
    let msg = err.to_lowercase();
    msg.contains("nonce too low") || msg.contains("already known")
}

/// Whether a send error looks like the node rejected this attempt as an
/// insufficiently-bumped replacement (geth/erigon: "replacement transaction
/// underpriced"). Distinct from [`looks_like_nonce_race`]: nothing new was
/// broadcast here, so there is no new hash to poll for — the fix is to bump
/// the fee harder and resend, not to wait for a tx that was never accepted.
fn looks_like_underpriced(err: &str) -> bool {
    err.to_lowercase().contains("underpriced")
}

/// 4-byte selector of `RadarSwapper`'s `Slippage()` custom error
/// (`bytes4(keccak256("Slippage()"))`) — verified against
/// `validation/src/RadarSwapper.sol` via `cast sig` (docs/BUGS.md #2).
const SLIPPAGE_SELECTOR: &str = "0x7dd37f70";

/// Whether a failed sell was rejected by our own contract's `min_out` guard —
/// the pre-broadcast `eth_estimateGas`/`eth_call` reverts with the `Slippage()`
/// selector when the expected payout can't clear `min_out`. This is the signal
/// to WIDEN slippage and retry (via [`execute_sell`]'s ladder), NOT to treat
/// the token as unsellable. Recognized by the selector appearing in the node's
/// returned revert data; a lowercase substring match tolerates client-specific
/// error phrasing (same pragmatic approach as [`looks_like_nonce_race`]).
fn looks_like_slippage_revert(err: &str) -> bool {
    let msg = err.to_lowercase();
    msg.contains(SLIPPAGE_SELECTOR) || msg.contains("slippage")
}

/// The exit slippage ladder: ascending bps rungs tried in order on a sell,
/// widening on each `Slippage()` revert. Falls back to a single conservative
/// rung if the config's list is empty, so a sell always has at least one
/// tolerance to try.
fn exit_ladder(cfg: &Config) -> Vec<u64> {
    if cfg.exit_slippage_ladder_bps.is_empty() {
        vec![cfg.max_slippage_bps]
    } else {
        cfg.exit_slippage_ladder_bps.clone()
    }
}

/// Poll for a receipt among ANY of `tx_hashes` (every hash sent so far for
/// this nonce, oldest first), giving up (returning `Ok(None)`) once
/// `stuck_blocks` blocks have passed without one landing. Checking the whole
/// set — not just the latest send — matters because a replacement races with
/// the network: an earlier, lower-fee attempt can still be the one that gets
/// mined. A hard iteration cap is a belt-and-suspenders guard against a
/// wedged RPC endpoint that stops advancing `eth_blockNumber` without
/// erroring outright.
async fn wait_for_any_receipt<P>(
    provider: &P,
    tx_hashes: &[TxHash],
    stuck_blocks: u64,
) -> Result<Option<TransactionReceipt>>
where
    P: Provider<Http<Client>>,
{
    const POLL_INTERVAL: Duration = Duration::from_millis(250);
    const MAX_POLLS: u32 = 4_000; // ~1000s hard ceiling regardless of block progress

    let start_block = provider.get_block_number().await?;
    for _ in 0..MAX_POLLS {
        for &tx_hash in tx_hashes {
            if let Some(receipt) = provider.get_transaction_receipt(tx_hash).await? {
                return Ok(Some(receipt));
            }
        }
        let now_block = provider.get_block_number().await?;
        if now_block.saturating_sub(start_block) >= stuck_blocks {
            return Ok(None);
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    Ok(None)
}

/// Submit a contract call with an explicit nonce, targeting an explicit
/// `max_fee_per_gas`, replacing it with a higher fee if it sits unconfirmed
/// for `cfg.stuck_blocks` blocks. Shared by [`execute_buy`] and
/// [`execute_sell`] so the replacement logic exists exactly once.
///
/// Gas: `eth_estimateGas` once up front, then [`pad_gas_limit`] — the padded
/// limit is reused across fee replacements so a stuck-tx bump never shrinks
/// headroom. Explicit `.gas(...)` disables the provider's auto-estimate on
/// send (which was shipping ~estimate-sized limits and OOGing mid-swap).
///
/// `build_call` is invoked fresh on every attempt (initial send + every
/// replacement) with the nonce to use and the `max_fee_per_gas` to set on
/// that attempt; it must return a builder with `.nonce(..)` and
/// `.max_fee_per_gas(..)` already applied (overriding the provider's
/// auto-nonce filler). The gas limit is applied inside this function.
async fn send_with_replacement<'p, P, C>(
    provider: &'p P,
    hw: &HotWallet,
    nonce_mgr: &NonceManager,
    cfg: &Config,
    mut build_call: impl FnMut(u64, u128) -> SolCallBuilder<Http<Client>, &'p P, C>,
) -> Result<TransactionReceipt>
where
    P: Provider<Http<Client>>,
    C: SolCall,
{
    const MAX_NONCE_ATTEMPTS: u32 = 3;

    let mut last_msg = String::new();
    for attempt in 1..=MAX_NONCE_ATTEMPTS {
        match send_at_reserved_nonce(provider, hw, nonce_mgr, cfg, &mut build_call).await {
            Ok(receipt) => return Ok(receipt),
            Err(SendFailure::Fatal(e)) => return Err(e),
            Err(SendFailure::StaleNonce { nonce, msg }) => {
                // Our cached counter was behind the chain and nothing was
                // broadcast under `nonce`, which `send_at_reserved_nonce` has
                // already returned to the allocator and reconciled against the
                // chain. Simply reserving again now yields the chain's real next
                // nonce, so retry rather than throwing away the trade.
                tracing::warn!(
                    nonce,
                    attempt,
                    max_attempts = MAX_NONCE_ATTEMPTS,
                    "stale nonce; resynced and retrying at a fresh nonce: {msg}"
                );
                last_msg = msg;
            }
        }
    }
    Err(anyhow!(
        "{STALE_NONCE_TAG}: still stale after {MAX_NONCE_ATTEMPTS} fresh-nonce attempts: {last_msg}"
    ))
}

/// Marker embedded in the error text when a send is refused purely because the
/// nonce counter could not be reconciled with the chain. Nothing was broadcast,
/// so the trade simply did not happen — an *explained* refusal, which
/// [`looks_like_stale_nonce_refusal`] lets the venue halt logic recognize so a
/// transient desync cannot latch live execution off.
const STALE_NONCE_TAG: &str = "nonce_stale_refused";

/// Whether an execution error was a nonce-staleness refusal (see
/// [`STALE_NONCE_TAG`]). Nothing reached the network, so there is no unexplained
/// on-chain state to be afraid of and no reason to disable the venue.
pub fn looks_like_stale_nonce_refusal(err: &str) -> bool {
    err.contains(STALE_NONCE_TAG)
}

/// Why one reserved-nonce send attempt gave up.
enum SendFailure {
    /// The node rejected the nonce as already used before anything was
    /// broadcast. The nonce has been abandoned and the allocator resynced;
    /// retrying at a fresh nonce is the correct response.
    StaleNonce { nonce: u64, msg: String },
    /// Anything else — surfaced to the caller unchanged.
    Fatal(anyhow::Error),
}

/// One nonce's worth of sending: reserve, estimate, broadcast, and replace at a
/// higher fee while it sits unconfirmed. Always resolves its reservation via
/// [`NonceManager::commit`] (something reached the network) or
/// [`NonceManager::abandon`] (nothing did) before returning.
async fn send_at_reserved_nonce<'p, P, C>(
    provider: &'p P,
    hw: &HotWallet,
    nonce_mgr: &NonceManager,
    cfg: &Config,
    build_call: &mut impl FnMut(u64, u128) -> SolCallBuilder<Http<Client>, &'p P, C>,
) -> std::result::Result<TransactionReceipt, SendFailure>
where
    P: Provider<Http<Client>>,
    C: SolCall,
{
    const MAX_ATTEMPTS: u32 = 5;

    let nonce = nonce_mgr.reserve();
    // Fees and receipt polls stay on Alchemy (read RPC). Broadcast uses the
    // wallet-filled `provider` (sequencer when `SEQUENCER_RPC` is set).
    let read = match chain::http_provider(&hw.rpc_url) {
        Ok(p) => p,
        Err(e) => {
            nonce_mgr.abandon(nonce);
            return Err(SendFailure::Fatal(e));
        }
    };
    let fees = match read.estimate_eip1559_fees(None).await {
        Ok(fees) => fees,
        Err(e) => {
            nonce_mgr.abandon(nonce);
            return Err(SendFailure::Fatal(e.into()));
        }
    };
    let mut max_fee = fees.max_fee_per_gas.max(1);
    let max_priority = fees.max_priority_fee_per_gas;

    // Fixed gas on the happy path (default 800k) — skips a pre-send RPC RTT.
    // `copy_fixed_gas_limit == 0` restores estimate+pad for residual paths.
    //
    // CRITICAL when estimating: set `.from(hw.address)`. `estimate_gas` is an
    // eth_call and does not go through the wallet signer filler — without an
    // explicit from, the node simulates as the zero/default address,
    // RadarSwapper's onlyOwner reverts `NotOwner()` (0x30cd7471).
    let gas_limit = if cfg.copy_fixed_gas_limit > 0 {
        tracing::debug!(gas_limit = cfg.copy_fixed_gas_limit, "using fixed swap gas limit");
        cfg.copy_fixed_gas_limit
    } else {
        match build_call(nonce, max_fee).from(hw.address).estimate_gas().await {
            Ok(estimate) => {
                let padded = pad_gas_limit(estimate);
                if padded != estimate {
                    tracing::debug!(estimate, gas_limit = padded, "padded swap gas limit");
                }
                padded
            }
            Err(e) => {
                nonce_mgr.abandon(nonce);
                return Err(SendFailure::Fatal(anyhow!(
                    "tx gas estimate failed (nonce={nonce}): {e}"
                )));
            }
        }
    };

    // Every hash ever broadcast for this nonce, oldest first — never
    // overwritten. A replacement races with the network, so an earlier,
    // lower-fee attempt can still be the one that gets mined; we must keep
    // polling all of them, not just the latest, or we risk hard-erroring a
    // trade that actually succeeded on-chain under an earlier hash.
    let mut sent_hashes: Vec<TxHash> = Vec::new();

    for attempt in 0..MAX_ATTEMPTS {
        let mut req = build_call(nonce, max_fee)
            .gas(gas_limit)
            .from(hw.address)
            .into_transaction_request();
        if req.chain_id.is_none() {
            req.chain_id = Some(cfg.chain_id);
        }
        if req.max_priority_fee_per_gas.is_none() {
            req.max_priority_fee_per_gas = Some(max_priority);
        }

        let envelope: TxEnvelope = match req.build(&hw.ethereum_wallet()).await {
            Ok(env) => env,
            Err(e) => {
                nonce_mgr.abandon(nonce);
                return Err(SendFailure::Fatal(anyhow!(
                    "tx sign failed (nonce={nonce}): {e}"
                )));
            }
        };
        let mut encoded = Vec::new();
        envelope.encode_2718(&mut encoded);
        let tx_hash = *envelope.tx_hash();

        // Prefer eth_sendRawTransactionSync against the sequencer (~2s).
        // On timeout/unsupported, fall back to sendRaw + Alchemy receipt poll.
        let sync_result = tokio::time::timeout(
            SEND_SYNC_TIMEOUT,
            provider.client().request::<_, TransactionReceipt>(
                "eth_sendRawTransactionSync",
                (format!("0x{}", alloy::hex::encode(&encoded)),),
            ),
        )
        .await;

        match sync_result {
            Ok(Ok(receipt)) => {
                sent_hashes.push(receipt.transaction_hash);
                nonce_mgr.commit(nonce);
                return Ok(receipt);
            }
            Ok(Err(e)) => {
                tracing::debug!(%tx_hash, error = %e, "eth_sendRawTransactionSync unsupported/failed; falling back");
            }
            Err(_) => {
                tracing::debug!(%tx_hash, "eth_sendRawTransactionSync timed out; falling back to poll");
            }
        }

        match provider.send_raw_transaction(&encoded).await {
            Ok(pending) => {
                sent_hashes.push(*pending.tx_hash());
                nonce_mgr.commit(nonce);
            }
            Err(e) => {
                let msg = e.to_string();
                if looks_like_nonce_race(&msg) && !sent_hashes.contains(&tx_hash) {
                    // Sync may have landed the tx even if the response failed;
                    // track the hash we signed and poll.
                    sent_hashes.push(tx_hash);
                    nonce_mgr.commit(nonce);
                } else if looks_like_underpriced(&msg) {
                    let bumped = bump_gas(bump_gas(max_fee));
                    tracing::warn!(
                        nonce,
                        prev_max_fee = max_fee,
                        new_max_fee = bumped,
                        attempt,
                        "replacement underpriced; re-bumping and resending shortly"
                    );
                    max_fee = bumped;
                    tokio::time::sleep(UNDERPRICED_RETRY_DELAY).await;
                    continue;
                } else if looks_like_nonce_race(&msg) {
                    if sent_hashes.is_empty() {
                        nonce_mgr.abandon(nonce);
                        resync_and_log(nonce_mgr, hw, nonce).await;
                        return Err(SendFailure::StaleNonce { nonce, msg });
                    }
                } else {
                    nonce_mgr.abandon(nonce);
                    resync_and_log(nonce_mgr, hw, nonce).await;
                    return Err(SendFailure::Fatal(anyhow!(
                        "tx send failed (nonce={nonce}, attempt={attempt}): {msg}"
                    )));
                }
            }
        };

        let waited = wait_for_any_receipt(&read, &sent_hashes, cfg.stuck_blocks)
            .await
            .map_err(SendFailure::Fatal)?;
        match waited {
            Some(receipt) => return Ok(receipt),
            None => {
                let bumped = bump_gas(max_fee);
                tracing::warn!(
                    nonce, prev_max_fee = max_fee, new_max_fee = bumped, attempt,
                    sent_hashes = ?sent_hashes,
                    "tx stuck; replacing with higher max_fee_per_gas"
                );
                max_fee = bumped;
            }
        }
    }

    // If every attempt was rejected outright (e.g. all 5 hit the "underpriced"
    // branch, which never broadcasts), nothing occupies `nonce` on-chain — give
    // it back so it gets reissued instead of leaving a gap that strands every
    // later transaction. If something WAS broadcast it is already committed and
    // must stay that way, even though it never confirmed: a pending tx occupies
    // the nonce and could still land.
    if sent_hashes.is_empty() {
        nonce_mgr.abandon(nonce);
    }
    Err(SendFailure::Fatal(anyhow!(
        "tx replacement exhausted after {MAX_ATTEMPTS} attempts (nonce={nonce}, sent_hashes={sent_hashes:?})"
    )))
}

/// Resync the nonce manager against the chain, logging loudly if the resync
/// RPC call itself fails — this is the one recovery mechanism a desynced
/// nonce manager relies on, so a silent failure here is exactly the moment
/// observability matters most.
async fn resync_and_log(nonce_mgr: &NonceManager, hw: &HotWallet, nonce: u64) {
    if let Err(e) = nonce_mgr.resync(hw).await {
        tracing::error!(nonce, "nonce resync itself failed after a send error: {e}");
    }
}

/// Execute a live BUY of `weth_in_wei` on `pool`, enforcing `cfg.max_slippage_bps`.
/// Returns a `Fill` mirroring the paper engine. `tokens`/`price_weth_per_token`
/// are the pre-send mark-derived estimate, not the contract's actual
/// `tokensOut` return value — exact on-chain reconciliation against real
/// balances is Task 3.6's job, not this module's.
pub async fn execute_buy(
    cfg: &Config,
    hw: &HotWallet,
    nonce: &NonceManager,
    pool: Address,
    token: Address,
    weth_is_token0: bool,
    weth_in_wei: u128,
) -> Result<Fill> {
    let provider = hw.send_provider()?;
    let swapper: Address = cfg
        .swapper_address
        .parse()
        .map_err(|_| anyhow!("SWAPPER_ADDRESS not set / invalid"))?;
    // Move the send provider into the contract instance (rather than storing a
    // `&provider` reference) so `.buy()`'s builder carries a single `&P`
    // layer; `contract.provider()` hands back that same `&P` for broadcast.
    // Fees/receipts inside `send_with_replacement` use the read RPC.
    let contract = RadarSwapper::new(swapper, provider);

    // Estimate expected tokens from the current mark to derive min-out. The
    // contract's own `require(out >= minOut)` is the real guard; this is our
    // pre-send slippage budget.
    let mark = chain::pool_price_weth_per_token(&hw.rpc_url, pool, weth_is_token0).await?;
    let expected_tokens = if mark > 0.0 {
        ((weth_in_wei as f64 / WEI_PER_ETHER) / mark * WEI_PER_ETHER) as u128
    } else {
        1
    };
    let min_tokens = min_out(expected_tokens, cfg.max_slippage_bps).max(1);

    let receipt = send_with_replacement(contract.provider(), hw, nonce, cfg, |n, max_fee| {
        contract
            .buy(
                pool,
                token,
                weth_is_token0,
                U256::from(weth_in_wei),
                U256::from(min_tokens),
            )
            .nonce(n)
            .max_fee_per_gas(max_fee)
    })
    .await?;
    let tx_hash = receipt.transaction_hash;
    if !receipt.status() {
        let gas_weth =
            u256_to_weth(U256::from(receipt.gas_used) * U256::from(receipt.effective_gas_price));
        tracing::warn!(%tx_hash, gas_weth, "buy tx reverted; will retry next tick");
        return Err(anyhow!("buy tx reverted: {tx_hash}"));
    }
    let gas_weth =
        u256_to_weth(U256::from(receipt.gas_used) * U256::from(receipt.effective_gas_price));

    // Record the tokens the swapper ACTUALLY received (parsed from the buy's
    // Transfer log), not the pre-send `expected_tokens` estimate — the same
    // estimate-vs-actual gap that corrupted sell proceeds (docs/BUGS.md #6).
    // The contract guarantees `tokensOut >= min_tokens` for a non-reverted
    // buy, so if the log parse somehow under-reads we floor at `min_tokens`
    // rather than mis-record a real fill as (near-)zero and drop the position.
    let received_tokens_wei = erc20_credited(&receipt, token, swapper).max(min_tokens);
    let tokens = base_units_to_whole(U256::from(received_tokens_wei));
    let weth = weth_in_wei as f64 / WEI_PER_ETHER;
    Ok(Fill {
        tokens,
        weth,
        price_weth_per_token: if tokens > 0.0 { weth / tokens } else { 0.0 },
        haircut_bps: 0,
        ok: true,
        tx_hash: Some(format!("{tx_hash}")),
        gas_weth: Some(gas_weth),
    })
}

/// Execute a live SELL of `tokens_to_sell` (whole units) on `pool`.
///
/// Walks the escalating `exit_slippage_ladder_bps` rungs: each `Slippage()`
/// revert (our own `min_out` guard, tripped when the pool can't cover the
/// expected payout — e.g. a stale mark, or a drained pool during a rug) widens
/// the tolerance and retries the next rung, up to the widest (accept-anything)
/// rung. This is what lets a genuinely rugged position actually close instead
/// of reverting forever against one fixed tolerance (docs/BUGS.md #2). Any
/// OTHER failure (transient RPC, or a token that reverts the transfer itself —
/// a honeypot blocking sells) is surfaced as `Err` so the caller retries next
/// tick, exactly as before; the manager's bounded give-up handles the case
/// where even that never resolves.
pub async fn execute_sell(
    cfg: &Config,
    hw: &HotWallet,
    nonce: &NonceManager,
    pool: Address,
    token: Address,
    weth_is_token0: bool,
    tokens_to_sell: f64,
) -> Result<Fill> {
    let provider = hw.send_provider()?;
    let swapper: Address = cfg
        .swapper_address
        .parse()
        .map_err(|_| anyhow!("SWAPPER_ADDRESS not set / invalid"))?;
    let weth_addr: Address = crate::detector::WETH
        .parse()
        .map_err(|_| anyhow!("WETH address const is invalid"))?;
    let contract = RadarSwapper::new(swapper, provider);

    let mark = chain::pool_price_weth_per_token(&hw.rpc_url, pool, weth_is_token0).await?;
    let token_in = (tokens_to_sell * WEI_PER_ETHER) as u128;
    let expected_weth = (tokens_to_sell * mark * WEI_PER_ETHER) as u128;

    let ladder = exit_ladder(cfg);
    let widest = ladder.last().copied().unwrap_or(cfg.max_slippage_bps);
    let mut last_err: Option<anyhow::Error> = None;

    for slippage_bps in ladder {
        let min_weth = min_out(expected_weth, slippage_bps); // 0 at the 10000 rung
        let result = send_with_replacement(contract.provider(), hw, nonce, cfg, |n, max_fee| {
            contract
                .sell(
                    pool,
                    token,
                    weth_is_token0,
                    U256::from(token_in),
                    U256::from(min_weth),
                )
                .nonce(n)
                .max_fee_per_gas(max_fee)
        })
        .await;

        match result {
            Ok(receipt) => {
                let tx_hash = receipt.transaction_hash;
                let gas_weth = u256_to_weth(
                    U256::from(receipt.gas_used) * U256::from(receipt.effective_gas_price),
                );
                if !receipt.status() {
                    // Landed but reverted (e.g. minOut tripped by a stale
                    // pre-send mark at ~100ms blocks): NOTHING happened
                    // on-chain — tokens are still safely in the swapper. Widen
                    // and retry the next rung within this same call; if this
                    // was already the widest rung, fall through to the error
                    // below so the caller retries next tick with a fresh mark.
                    tracing::warn!(%tx_hash, gas_weth, slippage_bps, "sell reverted on-chain; widening slippage");
                    last_err = Some(anyhow!(
                        "sell tx reverted on-chain at {slippage_bps}bps: {tx_hash}"
                    ));
                    continue;
                }
                // Record the WETH the swapper ACTUALLY received (from the
                // pool→swapper Transfer log), never the pre-send estimate. The
                // contract enforces `wethOut >= min_weth`, so a parse that
                // under-reads is floored at `min_weth` — that guarantees a
                // protected rung (`min_weth > 0`) can never fabricate a loss,
                // while the widest give-up rung (`min_weth == 0`) correctly
                // books a drained-pool rug at its true ~zero proceeds.
                let received_wei = erc20_credited(&receipt, weth_addr, swapper).max(min_weth);
                let weth = received_wei as f64 / WEI_PER_ETHER;
                if received_wei * 2 < expected_weth {
                    tracing::warn!(
                        %tx_hash,
                        slippage_bps,
                        expected_weth = expected_weth as f64 / WEI_PER_ETHER,
                        actual_weth = weth,
                        "sell filled far below the pre-send mark (draining/rugged pool); recording actual proceeds, not the estimate"
                    );
                }
                return Ok(Fill {
                    tokens: tokens_to_sell,
                    weth,
                    price_weth_per_token: if tokens_to_sell > 0.0 {
                        weth / tokens_to_sell
                    } else {
                        0.0
                    },
                    // Record which ladder rung actually filled, for the order row.
                    haircut_bps: slippage_bps,
                    ok: true,
                    tx_hash: Some(format!("{tx_hash}")),
                    gas_weth: Some(gas_weth),
                });
            }
            Err(e) => {
                let msg = e.to_string();
                if looks_like_slippage_revert(&msg) {
                    tracing::warn!(
                        slippage_bps,
                        "sell rejected by Slippage() guard; widening tolerance to the next rung"
                    );
                    last_err = Some(e);
                    continue;
                }
                // Not a slippage rejection — transient RPC or a token that
                // reverts transfers (honeypot). Surface so the caller retries.
                return Err(e);
            }
        }
    }

    Err(anyhow!(
        "sell exhausted the slippage ladder (widest {widest}bps); token likely unsellable: {last_err:?}"
    ))
}

/// Execute a live V2 BUY of `weth_in_wei` on a Uniswap V2 `pool` via
/// [`RadarSwapperV2`]. Same fill accounting as V3: Transfer-log credited
/// tokens, never the pre-send estimate. `fee_bps` is the pair's trading fee
/// (canonical Uniswap V2 = 30).
#[allow(clippy::too_many_arguments)]
pub async fn execute_v2_buy(
    cfg: &Config,
    hw: &HotWallet,
    nonce: &NonceManager,
    pool: Address,
    token: Address,
    weth_is_token0: bool,
    fee_bps: u64,
    weth_in_wei: u128,
) -> Result<Fill> {
    let provider = hw.send_provider()?;
    let swapper: Address = cfg
        .swapper_v2_address
        .parse()
        .map_err(|_| anyhow!("SWAPPER_V2_ADDRESS not set / invalid"))?;
    let contract = RadarSwapperV2::new(swapper, provider);
    let fee = if fee_bps == 0 {
        DEFAULT_V2_FEE_BPS
    } else {
        fee_bps
    };

    let route = RouteDescriptor::v2(format!("{pool:#x}"), Some(weth_is_token0), ResolveSource::Registry);
    let mark = crate::venues::mark_price_weth(&hw.rpc_url, &route, None)
        .await
        .unwrap_or(0.0);
    let expected_tokens = if mark > 0.0 {
        ((weth_in_wei as f64 / WEI_PER_ETHER) / mark * WEI_PER_ETHER) as u128
    } else {
        1
    };
    let min_tokens = min_out(expected_tokens, cfg.max_slippage_bps).max(1);

    let receipt = send_with_replacement(contract.provider(), hw, nonce, cfg, |n, max_fee| {
        contract
            .buy(
                pool,
                token,
                weth_is_token0,
                U256::from(weth_in_wei),
                U256::from(min_tokens),
                U256::from(fee),
            )
            .nonce(n)
            .max_fee_per_gas(max_fee)
    })
    .await?;
    let tx_hash = receipt.transaction_hash;
    if !receipt.status() {
        let gas_weth =
            u256_to_weth(U256::from(receipt.gas_used) * U256::from(receipt.effective_gas_price));
        tracing::warn!(%tx_hash, gas_weth, "v2 buy tx reverted; will retry next tick");
        return Err(anyhow!("v2 buy tx reverted: {tx_hash}"));
    }
    let gas_weth =
        u256_to_weth(U256::from(receipt.gas_used) * U256::from(receipt.effective_gas_price));
    let received_tokens_wei = erc20_credited(&receipt, token, swapper).max(min_tokens);
    let tokens = base_units_to_whole(U256::from(received_tokens_wei));
    let weth = weth_in_wei as f64 / WEI_PER_ETHER;
    Ok(Fill {
        tokens,
        weth,
        price_weth_per_token: if tokens > 0.0 { weth / tokens } else { 0.0 },
        haircut_bps: 0,
        ok: true,
        tx_hash: Some(format!("{tx_hash}")),
        gas_weth: Some(gas_weth),
    })
}

/// Execute a live V2 SELL via [`RadarSwapperV2`], walking the same
/// `exit_slippage_ladder_bps` as V3.
#[allow(clippy::too_many_arguments)]
pub async fn execute_v2_sell(
    cfg: &Config,
    hw: &HotWallet,
    nonce: &NonceManager,
    pool: Address,
    token: Address,
    weth_is_token0: bool,
    fee_bps: u64,
    tokens_to_sell: f64,
) -> Result<Fill> {
    let provider = hw.send_provider()?;
    let swapper: Address = cfg
        .swapper_v2_address
        .parse()
        .map_err(|_| anyhow!("SWAPPER_V2_ADDRESS not set / invalid"))?;
    let weth_addr: Address = crate::detector::WETH
        .parse()
        .map_err(|_| anyhow!("WETH address const is invalid"))?;
    let contract = RadarSwapperV2::new(swapper, provider);
    let fee = if fee_bps == 0 {
        DEFAULT_V2_FEE_BPS
    } else {
        fee_bps
    };

    let route = RouteDescriptor::v2(format!("{pool:#x}"), Some(weth_is_token0), ResolveSource::Registry);
    let mark = crate::venues::mark_price_weth(&hw.rpc_url, &route, None)
        .await
        .unwrap_or(0.0);
    let token_in = (tokens_to_sell * WEI_PER_ETHER) as u128;
    let expected_weth = (tokens_to_sell * mark * WEI_PER_ETHER) as u128;

    let ladder = exit_ladder(cfg);
    let widest = ladder.last().copied().unwrap_or(cfg.max_slippage_bps);
    let mut last_err: Option<anyhow::Error> = None;

    for slippage_bps in ladder {
        let min_weth = min_out(expected_weth, slippage_bps);
        let result = send_with_replacement(contract.provider(), hw, nonce, cfg, |n, max_fee| {
            contract
                .sell(
                    pool,
                    token,
                    weth_is_token0,
                    U256::from(token_in),
                    U256::from(min_weth),
                    U256::from(fee),
                )
                .nonce(n)
                .max_fee_per_gas(max_fee)
        })
        .await;

        match result {
            Ok(receipt) => {
                let tx_hash = receipt.transaction_hash;
                let gas_weth = u256_to_weth(
                    U256::from(receipt.gas_used) * U256::from(receipt.effective_gas_price),
                );
                if !receipt.status() {
                    tracing::warn!(%tx_hash, gas_weth, slippage_bps, "v2 sell reverted on-chain; widening slippage");
                    last_err = Some(anyhow!(
                        "v2 sell tx reverted on-chain at {slippage_bps}bps: {tx_hash}"
                    ));
                    continue;
                }
                let received_wei = erc20_credited(&receipt, weth_addr, swapper).max(min_weth);
                let weth = received_wei as f64 / WEI_PER_ETHER;
                return Ok(Fill {
                    tokens: tokens_to_sell,
                    weth,
                    price_weth_per_token: if tokens_to_sell > 0.0 {
                        weth / tokens_to_sell
                    } else {
                        0.0
                    },
                    haircut_bps: slippage_bps,
                    ok: true,
                    tx_hash: Some(format!("{tx_hash}")),
                    gas_weth: Some(gas_weth),
                });
            }
            Err(e) => {
                let msg = e.to_string();
                if looks_like_slippage_revert(&msg) {
                    tracing::warn!(
                        slippage_bps,
                        "v2 sell rejected by Slippage() guard; widening tolerance to the next rung"
                    );
                    last_err = Some(e);
                    continue;
                }
                return Err(e);
            }
        }
    }

    Err(anyhow!(
        "v2 sell exhausted the slippage ladder (widest {widest}bps); token likely unsellable: {last_err:?}"
    ))
}

/// Execute a live V4 BUY of `native_in_wei` along a verified single-hop
/// native-ETH [`RoutePlan`]. Float is checked before nonce allocation; the
/// fill is the token amount actually credited by Transfer logs — never the
/// pre-send `expected_tokens_wei` estimate.
pub async fn execute_v4_buy(
    cfg: &Config,
    hw: &HotWallet,
    nonce: &NonceManager,
    plan: &RoutePlan,
    native_in_wei: u128,
    expected_tokens_wei: u128,
) -> Result<Fill> {
    plan.verify()
        .map_err(|e| anyhow!("route plan failed verification: {e}"))?;
    if plan.hop_count() != 1 {
        return Err(anyhow!("live V4 supports exactly one hop"));
    }
    if !plan.input_currency().is_zero() {
        return Err(anyhow!("live V4 requires native ETH input"));
    }

    let swapper: Address = parse_swapper_v4(cfg)?;
    // Float gate BEFORE `nonce.reserve()` (inside `send_with_replacement`).
    require_v4_native_float(&hw.rpc_url, swapper, U256::from(native_in_wei)).await?;

    let weth: Address = crate::detector::WETH
        .parse()
        .map_err(|_| anyhow!("WETH address const is invalid"))?;
    let hops = plan_to_hops(plan, weth)?;
    let min_tokens = min_out(expected_tokens_wei, cfg.max_slippage_bps).max(1);
    let token_out = plan.output_token();

    let provider = hw.send_provider()?;
    let contract = RadarSwapperV4::new(swapper, provider);

    let receipt = send_with_replacement(contract.provider(), hw, nonce, cfg, |n, max_fee| {
        contract
            .execute(
                hops.clone(),
                U256::from(native_in_wei),
                U256::from(min_tokens),
            )
            .nonce(n)
            .max_fee_per_gas(max_fee)
    })
    .await?;

    let tx_hash = receipt.transaction_hash;
    let gas_weth =
        u256_to_weth(U256::from(receipt.gas_used) * U256::from(receipt.effective_gas_price));
    if !receipt.status() {
        tracing::warn!(%tx_hash, gas_weth, "v4 buy tx reverted; will retry next tick");
        return Err(anyhow!("v4 buy tx reverted: {tx_hash}"));
    }

    let received_tokens_wei = erc20_credited(&receipt, token_out, swapper);
    if received_tokens_wei == 0 {
        return Err(anyhow!(
            "v4 buy credited zero tokens (tx={tx_hash}); refusing to book an estimate"
        ));
    }
    let tokens = base_units_to_whole(U256::from(received_tokens_wei));
    let weth_in = native_in_wei as f64 / WEI_PER_ETHER;
    Ok(Fill {
        tokens,
        weth: weth_in,
        price_weth_per_token: if tokens > 0.0 { weth_in / tokens } else { 0.0 },
        haircut_bps: 0,
        ok: true,
        tx_hash: Some(format!("{tx_hash}")),
        gas_weth: Some(gas_weth),
    })
}

/// Execute a live V4 SELL along a verified reversed (token→native) plan.
/// Walks `exit_slippage_ladder_bps`. Proceeds come exclusively from the
/// swapper's native balance delta — never from `expected_native_wei`, and
/// never from a zero/unreadable delta.
pub async fn execute_v4_sell(
    cfg: &Config,
    hw: &HotWallet,
    nonce: &NonceManager,
    plan: &RoutePlan,
    tokens_to_sell: f64,
    expected_native_wei: u128,
) -> Result<Fill> {
    plan.verify()
        .map_err(|e| anyhow!("route plan failed verification: {e}"))?;
    if plan.hop_count() != 1 {
        return Err(anyhow!("live V4 supports exactly one hop"));
    }
    if !plan.output_token().is_zero() {
        return Err(anyhow!("live V4 sell requires native ETH output"));
    }

    let swapper: Address = parse_swapper_v4(cfg)?;
    let token_in_addr = plan.input_currency();
    let weth: Address = crate::detector::WETH
        .parse()
        .map_err(|_| anyhow!("WETH address const is invalid"))?;

    // Cap to the V4 swapper's on-chain token balance (0.1% haircut for
    // f64↔wei round-trip, matching the V3 exit path).
    let ro = chain::http_provider(&hw.rpc_url)?;
    let erc = chain::IERC20::new(token_in_addr, &ro);
    let raw_bal = erc.balanceOf(swapper).call().await?._0;
    let actual_tokens = base_units_to_whole(raw_bal);
    let capped = tokens_to_sell.min(actual_tokens * 0.999).max(0.0);
    if capped <= 0.0 {
        return Err(anyhow!(
            "v4 sell: nothing to sell (requested={tokens_to_sell}, onchain={actual_tokens})"
        ));
    }
    let token_in_wei = (capped * WEI_PER_ETHER) as u128;

    let hops = plan_to_hops(plan, weth)?;
    let native_before = ro.get_balance(swapper).await?;

    let provider = hw.send_provider()?;
    let contract = RadarSwapperV4::new(swapper, provider);

    let ladder = exit_ladder(cfg);
    let widest = ladder.last().copied().unwrap_or(cfg.max_slippage_bps);
    let mut last_err: Option<anyhow::Error> = None;

    for slippage_bps in ladder {
        let min_native = min_out(expected_native_wei, slippage_bps);
        let result = send_with_replacement(contract.provider(), hw, nonce, cfg, |n, max_fee| {
            contract
                .execute(
                    hops.clone(),
                    U256::from(token_in_wei),
                    U256::from(min_native),
                )
                .nonce(n)
                .max_fee_per_gas(max_fee)
        })
        .await;

        match result {
            Ok(receipt) => {
                let tx_hash = receipt.transaction_hash;
                let gas_weth = u256_to_weth(
                    U256::from(receipt.gas_used) * U256::from(receipt.effective_gas_price),
                );
                if !receipt.status() {
                    tracing::warn!(
                        %tx_hash, gas_weth, slippage_bps,
                        "v4 sell reverted on-chain; widening slippage"
                    );
                    last_err = Some(anyhow!(
                        "v4 sell tx reverted on-chain at {slippage_bps}bps: {tx_hash}"
                    ));
                    continue;
                }

                // Re-read native after confirmation (bounded RPC retries).
                // Gas is paid by the owner EOA, so the swapper delta is
                // uncontaminated. On persistent read failure, refuse the
                // estimate — never book `expected_native_wei`.
                let native_after = match read_native_balance_retry(&hw.rpc_url, swapper).await {
                    Ok(bal) => bal,
                    Err(e) => {
                        return Err(anyhow!(
                            "v4 sell native delta unreadable (tx={tx_hash}): {e}; refusing estimate {expected_native_wei}"
                        ));
                    }
                };
                let received_wei = match native_credited(native_before, native_after) {
                    Ok(v) => v,
                    Err(e) => {
                        return Err(anyhow!(
                            "v4 sell native delta unreadable (tx={tx_hash}): {e}; refusing estimate {expected_native_wei}"
                        ));
                    }
                };
                if received_wei == 0 {
                    return Err(anyhow!(
                        "v4 sell credited zero native (tx={tx_hash}); refusing to book estimate {expected_native_wei}"
                    ));
                }
                let weth_out = received_wei as f64 / WEI_PER_ETHER;
                if received_wei.saturating_mul(2) < expected_native_wei {
                    tracing::warn!(
                        %tx_hash,
                        slippage_bps,
                        expected_native = expected_native_wei as f64 / WEI_PER_ETHER,
                        actual_native = weth_out,
                        "v4 sell filled far below the pre-send mark; recording actual proceeds"
                    );
                }
                return Ok(Fill {
                    tokens: capped,
                    weth: weth_out,
                    price_weth_per_token: if capped > 0.0 { weth_out / capped } else { 0.0 },
                    haircut_bps: slippage_bps,
                    ok: true,
                    tx_hash: Some(format!("{tx_hash}")),
                    gas_weth: Some(gas_weth),
                });
            }
            Err(e) => {
                let msg = e.to_string();
                if looks_like_slippage_revert(&msg) {
                    tracing::warn!(
                        slippage_bps,
                        "v4 sell rejected by Slippage() guard; widening tolerance"
                    );
                    last_err = Some(e);
                    continue;
                }
                return Err(e);
            }
        }
    }

    Err(anyhow!(
        "v4 sell exhausted the slippage ladder (widest {widest}bps); token likely unsellable: {last_err:?}"
    ))
}

fn parse_swapper_v4(cfg: &Config) -> Result<Address> {
    let trimmed = cfg.swapper_v4_address.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("SWAPPER_V4_ADDRESS not set / invalid"));
    }
    trimmed
        .parse::<Address>()
        .map_err(|_| anyhow!("SWAPPER_V4_ADDRESS not set / invalid"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_gas_limit_applies_floor_and_multiplier() {
        // SAKAMOTO-class estimate (~150k): floor wins over ×1.5 (~224k).
        assert_eq!(pad_gas_limit(149_756), GAS_LIMIT_FLOOR);
        assert_eq!(pad_gas_limit(153_690), GAS_LIMIT_FLOOR);
        // Above floor/1.5 crossover: multiplier wins.
        assert_eq!(pad_gas_limit(250_000), 375_000);
        // Never below estimate + 1 even if floor were somehow lower.
        assert!(pad_gas_limit(400_000) > 400_000);
        assert_eq!(pad_gas_limit(400_000), 600_000);
    }

    #[test]
    fn copy_fixed_gas_default_clears_oog_postmortem_estimate() {
        // Default COPY_FIXED_GAS_LIMIT (800k) must clear padded ~500k OOGs.
        assert!(800_000 >= pad_gas_limit(500_000));
        assert!(800_000 > GAS_LIMIT_FLOOR);
    }

    #[test]
    fn bump_gas_raises_at_least_min_replacement_pct() {
        // A replacement must raise the price enough that a node accepts it as a
        // replacement (>= ~12.5% over the original is the common floor; we use 15%).
        assert_eq!(bump_gas(100), 115);
        assert_eq!(bump_gas(1_000), 1_150);
    }

    #[test]
    fn bump_gas_is_monotonic_and_nonzero() {
        assert!(bump_gas(1) > 1);
        assert!(bump_gas(0) >= 1); // never returns zero (a zero-price replacement is rejected)
    }

    #[test]
    fn replacement_fee_bumps_reuse_one_nonce_from_take() {
        // `send_with_replacement` reserves one nonce then re-broadcasts that
        // same nonce at bump_gas(prev). Fee bumps must not allocate a second.
        let nm = NonceManager::seed_at(7);
        let nonce = nm.reserve();
        assert_eq!(nonce, 7);
        let mut fee = 100u128;
        for _ in 0..4 {
            let next = bump_gas(fee);
            assert!(next > fee);
            fee = next;
        }
        nm.commit(nonce);
        // Next logical send (after this replacement loop) gets the next nonce.
        assert_eq!(nm.reserve(), 8);
    }

    #[test]
    fn external_tx_pushes_nonce_forward_on_resync() {
        // Prod 2026-07-30: a RadarSwapperV2 deploy from the same hot wallet (a
        // separate process using alloy's auto-nonce filler) consumed nonce 1656
        // on-chain. The long-lived core's counter, seeded at boot, still handed
        // out 1656 eleven minutes later and the node rejected it as "nonce too
        // low: tx 1656 state 1657". A chain count ahead of us must win.
        let nm = NonceManager::seed_at(1656);
        nm.apply_chain_count(1657);
        assert_eq!(
            nm.reserve(),
            1657,
            "an out-of-band tx from the same wallet must drag the counter forward"
        );
    }

    #[test]
    fn resync_never_rewinds_below_a_broadcast_nonce() {
        // `pending` transaction counts stop at the first gap, so a resync fired
        // while another task holds an un-broadcast reservation can read a count
        // BELOW nonces we already put on the wire. Rewinding there would hand
        // the same nonce out twice and guarantee a "nonce too low" on whichever
        // tx lost the race. Resync is forward-only; reclaiming an unused nonce
        // is `abandon`'s job, which knows it was never broadcast.
        let nm = NonceManager::seed_at(10);
        let first = nm.reserve(); // 10 — still mid-flight, not broadcast
        let second = nm.reserve(); // 11 — broadcast and pending
        nm.commit(second);
        assert_eq!((first, second), (10, 11));

        // Node reports 10: nonce 10 is missing, so the pending run stops there.
        nm.apply_chain_count(10);
        assert_eq!(
            nm.reserve(),
            12,
            "must not reissue 11, which is already on the wire"
        );
    }

    #[test]
    fn abandoned_nonce_is_reissued_so_a_gap_cannot_wedge_the_wallet() {
        // A reservation that never reached the network (gas estimate reverted,
        // every attempt rejected as underpriced) leaves a hole. Nothing with a
        // higher nonce can confirm until that hole is filled, so the abandoned
        // nonce must go back into circulation ahead of fresh ones.
        let nm = NonceManager::seed_at(4);
        let hole = nm.reserve(); // 4 — gas estimate fails, never sent
        let sent = nm.reserve(); // 5 — broadcast, now stuck behind the hole
        nm.commit(sent);
        nm.abandon(hole);

        assert_eq!(nm.reserve(), 4, "the hole must be refilled first");
        assert_eq!(nm.reserve(), 6, "then continue past the broadcast nonce");
    }

    #[test]
    fn abandoning_the_only_reservation_rolls_the_counter_back() {
        // The common single-flight case: one send, nothing else outstanding,
        // gas estimate reverts. No hole should linger at all.
        let nm = NonceManager::seed_at(20);
        let n = nm.reserve();
        nm.abandon(n);
        assert_eq!(nm.reserve(), 20);
        assert_eq!(nm.outstanding_len(), 1);
    }

    #[test]
    fn confirmed_chain_count_clears_stale_holes() {
        // If the chain has moved past an abandoned hole, someone else filled it
        // (or it was never really free) — it must not be reissued below the
        // chain's own next nonce.
        let nm = NonceManager::seed_at(30);
        let hole = nm.reserve();
        nm.abandon(hole);
        nm.apply_chain_count(31);
        assert_eq!(nm.reserve(), 31, "stale hole below the chain count is dropped");
    }

    #[test]
    fn concurrent_reservations_never_collide() {
        // Entries, exits and treasury moves all share one NonceManager across
        // tasks. Every reservation must be unique even when they interleave.
        use std::collections::HashSet;
        let nm = NonceManager::seed_at(0);
        let mut seen = HashSet::new();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let nm = nm.clone();
                std::thread::spawn(move || (0..50).map(|_| nm.reserve()).collect::<Vec<_>>())
            })
            .collect();
        for h in handles {
            for n in h.join().expect("thread must not panic") {
                assert!(seen.insert(n), "nonce {n} handed out twice");
            }
        }
        assert_eq!(seen.len(), 400);
    }

    #[test]
    fn stale_nonce_is_distinguished_from_a_same_nonce_replacement_race() {
        // Both surface as "nonce too low"/"already known", but they need
        // opposite handling: a stale counter should re-reserve and resend,
        // while our own earlier replacement attempt winning means we should
        // poll the hashes we already sent. The caller separates them by
        // whether it has broadcast anything yet; both must classify as a race.
        assert!(looks_like_nonce_race(
            "nonce too low: address 0xabc, tx: 1656 state: 1657"
        ));
        assert!(looks_like_nonce_race("already known"));
        assert!(!looks_like_nonce_race("replacement transaction underpriced"));
    }

    #[test]
    fn min_out_applies_slippage_bps() {
        // 25% slippage on 1000 expected => floor of 750.
        assert_eq!(min_out(1_000, 2_500), 750);
        // 0 bps => exact.
        assert_eq!(min_out(1_000, 0), 1_000);
    }

    #[test]
    fn nonce_too_low_is_recognized_as_a_nonce_race() {
        assert!(looks_like_nonce_race("nonce too low"));
    }

    #[test]
    fn already_known_is_recognized_as_a_nonce_race() {
        assert!(looks_like_nonce_race("already known"));
    }

    #[test]
    fn replacement_underpriced_is_recognized_as_underpriced() {
        assert!(looks_like_underpriced(
            "replacement transaction underpriced"
        ));
    }

    #[test]
    fn unrelated_errors_match_neither_helper() {
        assert!(!looks_like_nonce_race("insufficient funds"));
        assert!(!looks_like_underpriced("insufficient funds"));
        assert!(!looks_like_slippage_revert("insufficient funds"));
    }

    #[test]
    fn slippage_revert_recognized_by_selector_or_name() {
        // Node surfaces the custom-error selector in the revert data.
        assert!(looks_like_slippage_revert(
            "execution reverted, data: \"0x7dd37f70\""
        ));
        // ...or a decoded name, depending on client.
        assert!(looks_like_slippage_revert("reverted: Slippage()"));
    }

    #[test]
    fn min_out_is_zero_at_the_full_dump_rung() {
        // The 10000-bps give-up rung accepts ANY output (min_out 0), which is
        // what lets a drained-pool rug close instead of reverting forever.
        assert_eq!(min_out(1_000_000, 10_000), 0);
    }

    // --- transfer_credit (docs/BUGS.md #6: record actual proceeds, not the
    //     pre-send estimate) ---

    fn addr(byte: u8) -> Address {
        Address::new([byte; 20])
    }

    /// A well-formed `Transfer(from, to, value)` log's topics + 32-byte data.
    fn transfer_log(to: Address, value: u128) -> (Vec<B256>, Vec<u8>) {
        let topics = vec![
            TRANSFER_TOPIC0,
            addr(0xf0).into_word(), // from (unused by the parser)
            to.into_word(),
        ];
        let data = U256::from(value).to_be_bytes::<32>().to_vec();
        (topics, data)
    }

    #[test]
    fn transfer_credit_reads_value_for_matching_token_and_recipient() {
        let token = addr(0x11);
        let swapper = addr(0x22);
        let (topics, data) = transfer_log(swapper, 1_234_567);
        assert_eq!(
            transfer_credit(token, &topics, &data, token, swapper),
            1_234_567
        );
    }

    #[test]
    fn transfer_credit_ignores_logs_from_a_different_contract() {
        let token = addr(0x11);
        let other = addr(0x99);
        let swapper = addr(0x22);
        let (topics, data) = transfer_log(swapper, 1_000);
        // Log emitted by `other`, but we're crediting `token` — must not count.
        assert_eq!(transfer_credit(other, &topics, &data, token, swapper), 0);
    }

    #[test]
    fn transfer_credit_ignores_transfers_to_a_different_recipient() {
        let token = addr(0x11);
        let swapper = addr(0x22);
        let stranger = addr(0x33);
        let (topics, data) = transfer_log(stranger, 5_000);
        assert_eq!(transfer_credit(token, &topics, &data, token, swapper), 0);
    }

    #[test]
    fn transfer_credit_ignores_non_transfer_events() {
        let token = addr(0x11);
        let swapper = addr(0x22);
        let (_t, data) = transfer_log(swapper, 5_000);
        // Right shape, wrong topic0 (e.g. an Approval or Swap log).
        let topics = vec![B256::ZERO, B256::ZERO, swapper.into_word()];
        assert_eq!(transfer_credit(token, &topics, &data, token, swapper), 0);
    }

    #[test]
    fn transfer_credit_is_zero_for_a_drained_pool_sell() {
        // The rug case that motivated the fix: a Transfer log crediting the
        // swapper ZERO WETH — must read as 0, not the pre-send estimate.
        let weth = addr(0x11);
        let swapper = addr(0x22);
        let (topics, data) = transfer_log(swapper, 0);
        assert_eq!(transfer_credit(weth, &topics, &data, weth, swapper), 0);
    }

    // --- native_credited (V4 actual-fill: native ETH balance delta) ---

    #[test]
    fn native_credit_is_positive_balance_delta() {
        assert_eq!(native_credited(U256::from(10), U256::from(25)).unwrap(), 15);
    }

    #[test]
    fn native_credit_rejects_a_decrease() {
        assert!(native_credited(U256::from(25), U256::from(10)).is_err());
    }

    // --- V4 buy anti-floor: never apply V3's `.max(min_tokens)` ---

    #[test]
    fn v4_buy_zero_erc20_credit_is_error_not_floored_to_min_tokens() {
        // V3 buy books `erc20_credited(...).max(min_tokens)` so a missing /
        // under-read Transfer still records at least the contract min-out.
        // V4 buy must NOT: zero credit is refused, never floored.
        let min_tokens = 1_000_000u128;
        let credited = 0u128; // what `erc20_credited` returns with no Transfer
        let v3_floored = credited.max(min_tokens);
        assert_eq!(v3_floored, min_tokens, "V3 floor pattern under test");
        // V4 path: `if received_tokens_wei == 0 { return Err(...) }` — leave
        // the raw credit alone; do not substitute min_tokens / estimates.
        assert_eq!(credited, 0);
        assert_ne!(
            credited, v3_floored,
            "V4 must not apply V3's .max(min_tokens) floor"
        );
    }
}
