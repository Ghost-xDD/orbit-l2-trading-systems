//! `leader_watcher` — the copytrade entry head's supervised task (M1).
//!
//! Subscribes to ERC-20 `Transfer` logs gated server-side to the roster's
//! wallet addresses (two topic-filtered subscriptions over one WS
//! connection — `to ∈ roster` for buy signals, `from ∈ roster` for sell
//! signals; NOT a global Transfer firehose), then for each newly-seen
//! transaction fetches the full receipt and classifies it from the pattern
//! of ERC-20 transfers it contains:
//!
//! - **BUY**: WETH left the leader, some other token arrived.
//! - **SELL**: WETH arrived to the leader, some other token left.
//! - anything else (pure token transferIn/Out, LP add/remove — WETH and the
//!   other token move the SAME direction) is noise, and ignored — mirrors
//!   `execution::executor`'s own Transfer-log decoding pattern
//!   (`erc20_credited`/`transfer_credit`), generalized from "credited to our
//!   own known recipient" to "any leader, either direction".
//!
//! **Native-ETH buys (2026-07-24, confirmed against live Hunter txs on
//! Blockscout — `0xd3ea…`, `0xfc86…`, `0xb4d9…`):** some routers (this
//! chain's default swap router included) take raw ETH as `tx.value` and
//! wrap it to WETH *internally* rather than the leader pre-holding WETH —
//! WETH then only ever appears as a `Transfer` between the router/pool/mint
//! address, never touching the leader directly, so the WETH-`Transfer`-based
//! rule above misses these entirely (`weth_out` would read 0 for a real
//! buy). `classify_leader_tx` falls back to the tx's own native `value` as
//! the WETH-out leg when the leader is the tx's sender and the log-based
//! scan found nothing — see its doc comment. This only covers native-ETH
//! **buys**. Sell-for-native-ETH is handled separately below: receipt logs
//! decide whether to mirror, while an optional trace only enriches analytics.
//!
//! **Smart-wallet-funded native buys (2026-07-27):** `tx.value` covers only
//! the case where the leader's own EOA attaches the ETH. When the leader
//! instead calls a contract that forwards ETH into the router out of its own
//! balance, `tx.value` is 0, no WETH `Transfer` exists, and the buy was
//! dropped silently — measured at 11 of one leader's V4 buys in a single day,
//! including a ~0.2 WETH entry. [`v4_native_quote_paid`] recovers the size
//! from the receipt's own `PoolManager.Swap` deltas instead, which costs no
//! extra RPC and is more accurate than `tx.value` (already net of router and
//! hook fees). Note this restores *visibility*; whether such a trade can be
//! copied live is a separate question owned by the V4 executor.
//!
//! **Sell-side native/internal proceeds (2026-07-24):** the gap above IS
//! covered now, but split across two independent concerns rather than
//! fixed by making the classifier itself trace-aware:
//!
//! 1. **Deciding whether to mirror the exit** never needed the proceeds
//!    amount in the first place — M1 always mirrors a sell as a full
//!    `pct: 100` exit (see `ManagerCommand::LeaderSell`'s doc comment), so
//!    "did the leader's position-token leave their wallet in a real swap"
//!    is answered from the log-scanned `token_deltas` plus receipt-level
//!    swap evidence (a WETH `Transfer` or V3 `Swap` event), via
//!    [`decide_sell_fallback`] — no extra RPC or tracing.
//! 2. **Measuring the proceeds** (for `leader_trades`' shadow log only —
//!    `leader_price_weth`, slippage) is comparatively unimportant and, when
//!    the WETH leg never touched the leader as a `Transfer`, only
//!    recoverable via `debug_traceTransaction`. `handle_sell` fires the
//!    mirror FIRST, then spawns all latency/proceeds/shadow enrichment so it
//!    cannot block either the exit or the watcher event loop.
//!
//! A BUY runs the dust + MC-window filters (`copytrade::filters`); an
//! actionable one gets the Layer A shadow sim + a real paper `copy_enter`.
//! Every non-dust trade gets a Layer B shadow mark regardless. A SELL is
//! mirrored via `ManagerCommand::LeaderSell` if we have an open position for
//! that token — see that variant's doc comment for why M1 always mirrors a
//! sell as a full exit (`pct: 100`) rather than a size-proportional partial.
//!
//! Heartbeat contract (unchanged from M0's doc comment): beats on a fixed
//! timer tick, NOT on decoded leader trades — those are sparse (quiet
//! stretches of many minutes are normal for a roster of 2 wallets), so
//! beating only on trades would trip `/health` into false-degraded during
//! legitimate quiet. See the plan's "Supervision fit" section.

use super::filters::{self, Classification};
use super::roster::RosterState;
use super::shadow;
use crate::chain;
use crate::config::Config;
use crate::control::{ControlState, ExecMode};
use crate::detector;
use crate::execution::entry::{self as exposure_entry, ExposureLimits};
use crate::execution::paper;
use crate::execution::{self, ManagerRegistry, PaperEnterError};
use crate::store::Store;
use crate::supervise::Heartbeat;
use crate::types::NewLeaderTrade;
use alloy::primitives::{b256, Address, Bytes, TxHash, B256, U256};
use alloy::providers::Provider;
use alloy::rpc::types::{Filter, Log, TransactionReceipt};
use futures_util::StreamExt;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, Semaphore};

/// keccak256("Transfer(address,address,uint256)") — same constant
/// `execution::executor` uses for its own (recipient-scoped) decode.
const TRANSFER_TOPIC0: B256 =
    b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

/// Beat on this fixed cadence regardless of trade activity — see this file's
/// doc comment. Comfortably inside `Config::leader_ws_staleness_secs`'s
/// default (150s) with the "~3x" margin `supervise::spawn_supervised`
/// recommends.
const HEARTBEAT_TICK: Duration = Duration::from_secs(30);

/// Bounded de-dup window for transaction hashes already processed this
/// connection — both the "to roster" and "from roster" subscriptions fire
/// for the SAME tx on an ordinary buy (WETH leaves the leader; the token
/// arrives), so without this every buy would be classified (and RPC'd for
/// its receipt) twice.
const TX_DEDUP_CAP: usize = 4096;
/// Bound detached revm/RPC buy work so a burst cannot exhaust the connection
/// pool or delay every subsequent leader transaction.
const MAX_IN_FLIGHT_BUYS: usize = 16;

/// A leader's `entry_leader`-mirror wrapper is fire-and-forget; a full mirror
/// on ANY sell signal (see the module doc comment) is `pct: 100`.
const FULL_EXIT_PCT: u8 = 100;

/// B3 (2026-07-26 plan): once a leader's sell would bring their OWN tracked
/// remaining position below this fraction of what it was before the sell,
/// treat them as effectively out and mirror a full exit rather than a
/// precise-but-pointless proportional trim of the last sliver. Matches the
/// plan's tail-case reasoning: a 29/52-sell bleed-out should end in one full
/// exit on our side well before the leader's own 52nd sell.
const LEADER_EFFECTIVELY_OUT_FRACTION: f64 = 0.05;

/// B3 proportional leader-sell mirroring: what `LeaderSell.pct` should be for
/// this sell, given the leader's tracked token balance immediately BEFORE it
/// (see `Store::leader_token_balance`). Pure — no RPC, no store — so the
/// asymmetric rounding and "leader effectively out" floor are unit-testable
/// without a database. `prior_balance <= 0.0` (never seen a buy for this
/// pair, or a buggy/incomplete tally — e.g. we started watching mid-position)
/// means there is no usable baseline to compute a fraction FROM, so this
/// fails safe to a full-exit mirror — today's only behavior — rather than
/// guess at a percentage. `sell_amount <= 0.0` is likewise defensive only.
fn compute_mirror_pct(sell_amount: f64, prior_balance: f64) -> u8 {
    if prior_balance <= 0.0 || sell_amount <= 0.0 {
        return FULL_EXIT_PCT;
    }
    // Asymmetric rounding (2026-07-26 plan, explicit ask): prefer selling
    // slightly more of OUR position over leaving a rounding remainder as an
    // unsellable-in-practice dust tail — `ceil`, not `round`.
    let raw_pct = (sell_amount / prior_balance * 100.0).ceil();
    let remaining_after = (prior_balance - sell_amount).max(0.0);
    if raw_pct >= 100.0 || remaining_after < prior_balance * LEADER_EFFECTIVELY_OUT_FRACTION {
        FULL_EXIT_PCT
    } else {
        raw_pct.clamp(1.0, 100.0) as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Buy,
    Sell,
}

#[derive(Debug, Clone, Copy)]
struct DecodedTrade {
    side: Side,
    token: Address,
    token_amount_wei: u128,
    /// `None` means the receipt proved a sell but did not expose proceeds
    /// paid to the leader; background trace enrichment may recover them.
    weth_amount_wei: Option<u128>,
}

fn wei_to_ether(wei: u128) -> f64 {
    wei as f64 / super::WEI_PER_ETHER
}

use crate::venues::pool_key::parse_pool_manager;
use alloy::sol;

sol! {
    #[sol(rpc)]
    contract IUniswapV2PairOrient {
        function token0() external view returns (address);
    }
}

/// Decode a single ERC-20 `Transfer(address indexed from, address indexed
/// to, uint256 value)` log generically — any token, any parties. Unlike
/// `execution::executor::transfer_credit` (scoped to one known token +
/// recipient — our own swap fills), this has no address filter of its own;
/// the caller applies whatever direction/party logic it needs.
fn decode_transfer(log: &Log) -> Option<(Address, Address, Address, u128)> {
    let topics = log.topics();
    if topics.len() < 3 || topics[0] != TRANSFER_TOPIC0 {
        return None;
    }
    let data = log.data().data.as_ref();
    if data.len() < 32 {
        return None;
    }
    let token = log.inner.address;
    let from = Address::from_word(topics[1]);
    let to = Address::from_word(topics[2]);
    let value = u128::try_from(U256::from_be_slice(&data[..32])).unwrap_or(u128::MAX);
    Some((token, from, to, value))
}

/// One `eth_getTransactionByHash` for the fields surface classification and
/// the native-value buy fallback both need — never two round trips.
async fn fetch_tx_to_and_input(
    provider: &chain::HttpProvider,
    tx_hash: TxHash,
) -> anyhow::Result<(Option<Address>, Bytes, Option<U256>)> {
    Ok(match provider.get_transaction_by_hash(tx_hash).await? {
        Some(t) => (t.to, t.input, Some(t.value)),
        None => (None, Bytes::new(), None),
    })
}

/// Native quote a V4 swap cost the leader, read from the receipt's own
/// `PoolManager.Swap` logs — no extra RPC. Covers the smart-wallet-funded
/// shape that no other signal in the receipt describes: an intermediary
/// contract forwards native ETH into the router, so `tx.value` is zero and
/// there is no WETH `Transfer` anywhere.
///
/// The reconciliation *is* the safety check. We know exactly how much of the
/// target token reached the leader from its ERC-20 `Transfer` logs; if one
/// side of the netted swap deltas equals that number to the wei, that side is
/// definitively the token and the other side is definitively the quote. A
/// mismatch means multi-hop, an unaccounted skim, or a pool we misread, and
/// this returns `None` so the caller falls through rather than guessing.
///
/// Requiring the target to be the *only* ERC-20 that moved is what proves the
/// quote is native ETH rather than an ERC-20: V4 settles ERC-20 currencies
/// with `Transfer`s to/from the `PoolManager`, so an ERC-20-quoted pool always
/// leaves a second token in the receipt. Native ETH leaves none.
fn v4_native_quote_paid(
    receipt: &TransactionReceipt,
    pool_manager: Option<Address>,
    token_deltas: &HashMap<Address, (u128, u128)>,
) -> Option<u128> {
    let (net0, net1) = crate::venues::extract::v4_swap_net_deltas(receipt, pool_manager?)?;
    if token_deltas.len() != 1 {
        return None;
    }
    let (token, (token_in, token_out)) = token_deltas.iter().next()?;
    if *token_in == 0 || *token_out != 0 {
        return None;
    }
    let received = i128::try_from(*token_in).ok()?;
    let paid = if net1 == received && net0 < 0 {
        net0
    } else if net0 == received && net1 < 0 {
        net1
    } else {
        tracing::debug!(
            tx = %receipt.transaction_hash, %token, net0, net1, token_in,
            "v4 swap deltas did not reconcile with the token credited to the leader; not sizing this buy from logs"
        );
        return None;
    };
    u128::try_from(paid.checked_neg()?).ok()
}

/// Classify `leader`'s transaction from its full receipt — see the module
/// doc comment for the BUY/SELL/noise decision rule, including the
/// native-ETH-buy fallback below. Log-scan is the fast path; the actual
/// decision is [`decide_trade`] (kept pure/separate so it's unit-testable
/// without a constructed `TransactionReceipt`).
async fn classify_leader_tx(
    provider: &chain::HttpProvider,
    receipt: &TransactionReceipt,
    leader: Address,
    weth: Address,
    pool_manager: Option<Address>,
) -> Option<DecodedTrade> {
    let mut weth_in: u128 = 0;
    let mut weth_out: u128 = 0;
    let mut token_deltas: HashMap<Address, (u128, u128)> = HashMap::new(); // (in, out)
    let mut has_swap_evidence = false;
    // Largest WETH Transfer that never touches the leader — the wrap /
    // router↔pool / unwrap notional on native-settled swaps. Prefer this
    // over raw `tx.value` (buy) or post-fee native payout traces (sell):
    // those include protocol fees outside the pool fill.
    // Confirmed 2026-07-24 against Artcoin buy `0x8fc0…` (tx.value 0.2,
    // swap notional 0.198) and sell `0xb179…` (native credit 0.1807,
    // swap notional 0.1825).
    let mut weth_swap_notional: u128 = 0;

    for log in receipt.inner.logs() {
        if log.topics().first() == Some(&chain::swaps::SWAP_TOPIC0)
            || crate::venues::extract::is_recognized_swap_log(log)
        {
            has_swap_evidence = true;
        }
        let Some((token, from, to, value)) = decode_transfer(log) else {
            continue;
        };
        if token == weth {
            // Native-settled swaps still move WETH between the pool/router,
            // even when no WETH Transfer directly touches the leader.
            has_swap_evidence = true;
            if to == leader {
                weth_in = weth_in.saturating_add(value);
            } else if from == leader {
                weth_out = weth_out.saturating_add(value);
            } else {
                weth_swap_notional = weth_swap_notional.max(value);
            }
        } else {
            let entry = token_deltas.entry(token).or_insert((0, 0));
            if to == leader {
                entry.0 = entry.0.saturating_add(value);
            }
            if from == leader {
                entry.1 = entry.1.saturating_add(value);
            }
        }
    }

    if let Some(trade) = decide_trade(
        weth_in,
        weth_out,
        &token_deltas,
        || tracing::debug!(tx = %receipt.transaction_hash, %leader, "multiple tokens received in one tx; picking the largest as the copy target"),
    ) {
        return Some(trade);
    }

    // Native-settled sell fallback. Receipt-level swap evidence is mandatory:
    // token deltas alone also describe a wallet send, bridge/stake deposit,
    // burn, or CEX deposit and must never trigger a full mirrored exit.
    // Prefer the receipt WETH swap notional when present so we don't need a
    // trace round-trip (and don't understate the fill by the router fee).
    if let Some(trade) = decide_sell_fallback(
        weth_in,
        weth_out,
        has_swap_evidence,
        &token_deltas,
        weth_swap_notional,
    ) {
        return Some(trade);
    }

    // Native-ETH-buy fallback (see module doc comment). Only the tx's sender
    // can attach native `value`, so this can only ever supply a BUY leg —
    // gated on `weth_out == 0` (the log scan found no WETH leaving the
    // leader) and `receipt.from == leader` (the leader actually paid for
    // this tx, not merely a party to one of its logs) to avoid a wasted RPC
    // call on every already-classified or every non-leader-initiated tx.
    //
    // 2026-07-24: also require `has_swap_evidence` — a plain native-ETH
    // transfer to a contract that merely forwards a token to the leader
    // (e.g. a claim/airdrop/vesting contract, or a bridge payout) has
    // `receipt.from == leader` and a nonzero token delta with NO real swap,
    // and must not be mistaken for a buy. A real swap always leaves either
    // a WETH `Transfer` (router wraps then swaps) or a pool `Swap` event
    // (`chain::swaps::SWAP_TOPIC0` / the V2/V4 topics `venues::extract`
    // knows about) somewhere in the receipt.
    //
    // Prefer the receipt WETH swap notional over raw `tx.value`: routers on
    // this chain commonly skim a fee from the attached ETH before wrapping,
    // so `tx.value` overstates the pool fill (and therefore leader price).
    if weth_out == 0 && receipt.from == leader && has_swap_evidence {
        let mut funded_out = weth_swap_notional;
        // Tried before `tx.value` because it needs no round-trip and is the
        // more accurate number of the two: it is the pool's own accounting,
        // already net of router and hook fees that `tx.value` includes.
        if funded_out == 0 {
            funded_out = v4_native_quote_paid(receipt, pool_manager, &token_deltas).unwrap_or(0);
        }
        if funded_out == 0 {
            match fetch_tx_to_and_input(provider, receipt.transaction_hash).await {
                Ok((_, _, Some(native_value))) => {
                    funded_out = u128::try_from(native_value).unwrap_or(u128::MAX);
                }
                Ok((_, _, None)) => {}
                Err(e) => {
                    tracing::debug!(tx = %receipt.transaction_hash, ?e, "native-value fallback fetch failed");
                }
            }
        }
        if funded_out > 0 {
            return decide_trade(
                weth_in,
                funded_out,
                &token_deltas,
                || tracing::info!(tx = %receipt.transaction_hash, %leader, "ambiguous native-funded buy: multiple one-way token destinations; not copying"),
            );
        }
    }
    None
}

/// The actual BUY/SELL/noise decision, pure over already-summed wallet-level
/// deltas — see the module doc comment for the base rule (WETH one way, the
/// other token the opposite way).
///
/// A plain net-delta match on its own is NOT enough to call something a
/// swap: an LP add sends WETH out AND some token X out (same direction —
/// excluded from "buy candidate" since X's `in == 0`) while a fungible LP
/// share token arrives; an LP remove/vault-withdraw burns a receipt token
/// (`out > 0`) while WETH AND some underlying asset both arrive. Both would
/// otherwise net exactly like a real swap of "the LP/receipt token", sized
/// at the WETH that just happened to move alongside it. So beyond finding
/// the best candidate, this also requires no OTHER non-WETH, non-candidate
/// token moved one-way in the same tx (a pass-through multi-hop token, which
/// has both `in > 0` and `out > 0`, is fine and ignored) — if one did, this
/// is at best a bundled/composite tx we can't safely attribute, so it's
/// treated as noise rather than a mis-sized copy signal.
/// 2026-07-24 tightening: candidates are now restricted to strictly
/// one-way tokens (`i > 0 && o == 0` for a buy) — a pass-through token
/// (both legs > 0, routed through then forwarded) is excluded entirely
/// rather than merely outranked, and if MORE THAN ONE strictly one-way
/// destination exists this is a genuinely ambiguous/composite transaction
/// (e.g. a multi-target batch swap) that must fail closed rather than
/// guess via "pick the largest" — the plan's `ambiguous_target` case.
fn decide_trade(
    weth_in: u128,
    weth_out: u128,
    token_deltas: &HashMap<Address, (u128, u128)>,
    on_ambiguous: impl FnOnce(),
) -> Option<DecodedTrade> {
    if weth_out > 0 {
        let candidates: Vec<_> = token_deltas
            .iter()
            .filter(|(_, (i, o))| *i > 0 && *o == 0)
            .collect();
        if candidates.len() > 1 {
            on_ambiguous();
            return None; // multiple one-way destinations — can't safely attribute a single copy target.
        }
        if let Some((token, (in_amt, _))) = candidates.first() {
            let other_one_way_out = token_deltas
                .iter()
                .any(|(t, (i, o))| t != *token && *o > 0 && *i == 0);
            if other_one_way_out {
                return None; // LP add / composite tx riding alongside a WETH leg — not a clean buy.
            }
            return Some(DecodedTrade {
                side: Side::Buy,
                token: **token,
                token_amount_wei: *in_amt,
                weth_amount_wei: Some(weth_out),
            });
        }
    }
    if weth_in > 0 {
        let candidates: Vec<_> = token_deltas
            .iter()
            .filter(|(_, (i, o))| *o > 0 && *i == 0)
            .collect();
        if candidates.len() > 1 {
            on_ambiguous();
            return None; // multiple one-way sources — can't safely attribute a single copy target.
        }
        if let Some((token, (_, out_amt))) = candidates.first() {
            let other_one_way_in = token_deltas
                .iter()
                .any(|(t, (i, o))| t != *token && *i > 0 && *o == 0);
            if other_one_way_in {
                return None; // LP remove / vault withdrawal riding alongside a WETH leg — not a clean sell.
            }
            return Some(DecodedTrade {
                side: Side::Sell,
                token: **token,
                token_amount_wei: *out_amt,
                weth_amount_wei: Some(weth_in),
            });
        }
    }
    None
}

/// Fast, log-only "did the leader sell some token" signal — deliberately
/// independent of whether the WETH/native proceeds are visible at all. See
/// the module doc comment's "sell-side native/internal proceeds" section:
/// deciding to mirror an exit doesn't need the proceeds amount (M1 always
/// mirrors a full `pct: 100` exit regardless of size), only "did a
/// non-WETH token leave the leader's wallet in a clean, one-way,
/// non-LP-remove-shaped way" — so unlike `decide_trade`'s sell branch this
/// never gates on `weth_in > 0`. Same LP-remove/vault-withdrawal guard as
/// `decide_trade` (a competing one-way-IN token alongside the candidate
/// means this is a composite/redemption tx, not a clean sell).
fn decide_sell_signal(token_deltas: &HashMap<Address, (u128, u128)>) -> Option<(Address, u128)> {
    let candidates: Vec<_> = token_deltas
        .iter()
        .filter(|(_, (i, o))| *o > 0 && *i == 0)
        .collect();
    if candidates.len() != 1 {
        return None;
    }
    let (token, (_, out_amt)) = candidates.iter().max_by_key(|(_, (_, o))| *o)?;
    let other_one_way_in = token_deltas
        .iter()
        .any(|(t, (i, o))| t != *token && *i > 0 && *o == 0);
    if other_one_way_in {
        return None; // LP remove / vault withdrawal — not a clean sell of one token.
    }
    Some((**token, *out_amt))
}

/// Guarded native-settled sell decision, split out for regression testing.
/// `weth_swap_notional` is the largest leader-excluding WETH Transfer in the
/// receipt (pool→router / unwrap burn); when nonzero it becomes the sell's
/// WETH size so we don't understate the fill by post-swap router fees.
fn decide_sell_fallback(
    weth_in: u128,
    weth_out: u128,
    has_swap_evidence: bool,
    token_deltas: &HashMap<Address, (u128, u128)>,
    weth_swap_notional: u128,
) -> Option<DecodedTrade> {
    if weth_in != 0 || weth_out != 0 || !has_swap_evidence {
        return None;
    }
    let (token, out_amt) = decide_sell_signal(token_deltas)?;
    Some(DecodedTrade {
        side: Side::Sell,
        token,
        token_amount_wei: out_amt,
        weth_amount_wei: (weth_swap_notional > 0).then_some(weth_swap_notional),
    })
}

/// Best-effort recovery of a sell's native-ETH proceeds via
/// `debug_traceTransaction`'s `callTracer`. ERC-20 WETH transfers are not
/// call-frame native `value` and are deliberately not claimed as covered.
/// Called only from spawned shadow enrichment after the mirror is sent.
///
/// Alchemy's `debug_traceTransaction` is flaky in practice — empirically
/// ~1-in-3 calls spuriously error even on a tier that genuinely has access
/// (confirmed 2026-07-24 against this chain) — hence the small retry loop.
/// A persistent failure just means this one trade's shadow log has no
/// proceeds/slippage number, not a missed exit.
async fn fetch_native_payout_via_trace(
    provider: &chain::HttpProvider,
    tx_hash: TxHash,
    leader: Address,
) -> Option<u128> {
    const ATTEMPTS: usize = 2;
    const RETRY_DELAY: Duration = Duration::from_millis(300);
    const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);
    for attempt in 0..ATTEMPTS {
        match tokio::time::timeout(
            ATTEMPT_TIMEOUT,
            try_trace_native_payout(provider, tx_hash, leader),
        )
        .await
        {
            Ok(Ok(v)) if v > 0 => return Some(v),
            Ok(Ok(_)) => return None,
            Ok(Err(e)) => {
                tracing::debug!(%tx_hash, attempt, ?e, "native-payout trace fallback failed");
            }
            Err(_) => tracing::debug!(%tx_hash, attempt, "native-payout trace fallback timed out"),
        }
        if attempt + 1 < ATTEMPTS {
            tokio::time::sleep(RETRY_DELAY).await;
        }
    }
    None
}

/// Single `debug_traceTransaction` attempt. Uses the largest one-frame native
/// payment to avoid adding unrelated router refunds or bundled transfers.
async fn try_trace_native_payout(
    provider: &chain::HttpProvider,
    tx_hash: TxHash,
    leader: Address,
) -> anyhow::Result<u128> {
    let params = serde_json::json!([format!("{tx_hash:#x}"), {"tracer": "callTracer"}]);
    let frame: serde_json::Value = provider
        .client()
        .request("debug_traceTransaction", params)
        .await?;
    Ok(max_native_value_to(&frame, leader))
}

/// Finds the largest `value` on any call frame paying `leader`, Geth
/// `callTracer` output shape (`to`/`value`/nested `calls`).
fn max_native_value_to(node: &serde_json::Value, leader: Address) -> u128 {
    let mut largest: u128 = 0;
    let to_matches = node
        .get("to")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<Address>().ok())
        == Some(leader);
    if to_matches {
        if let Some(parsed) = node.get("value").and_then(parse_trace_value) {
            largest = parsed;
        }
    }
    if let Some(calls) = node.get("calls").and_then(|v| v.as_array()) {
        for c in calls {
            largest = largest.max(max_native_value_to(c, leader));
        }
    }
    largest
}

fn parse_trace_value(value: &serde_json::Value) -> Option<u128> {
    if value.is_number() {
        let number = value.as_number()?;
        if number.is_f64() {
            return None;
        }
        return number.to_string().parse::<u128>().ok();
    }
    let raw = value.as_str()?;
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u128::from_str_radix(hex, 16).ok()
    } else {
        raw.parse::<u128>().ok()
    }
}

async fn fetch_receipt(
    provider: &chain::HttpProvider,
    tx_hash: TxHash,
) -> anyhow::Result<Option<TransactionReceipt>> {
    Ok(provider.get_transaction_receipt(tx_hash).await?)
}

async fn fetch_receipt_with_retry(
    provider: &chain::HttpProvider,
    tx_hash: TxHash,
) -> anyhow::Result<Option<TransactionReceipt>> {
    const ATTEMPTS: usize = 3;
    const RETRY_DELAY: Duration = Duration::from_millis(150);
    let mut last_error = None;
    for attempt in 0..ATTEMPTS {
        match fetch_receipt(provider, tx_hash).await {
            Ok(Some(receipt)) => return Ok(Some(receipt)),
            Ok(None) => last_error = None,
            Err(e) => last_error = Some(e),
        }
        if attempt + 1 < ATTEMPTS {
            tokio::time::sleep(RETRY_DELAY).await;
        }
    }
    match last_error {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

/// Aggressive receipt race for sequencer-feed detections: the feed sees the
/// tx before public RPCs typically have the receipt, so spin with a tight
/// backoff (~20–50ms) for up to ~2s instead of the Alchemy log path's
/// 3×150ms cadence.
async fn fetch_receipt_aggressive(
    provider: &chain::HttpProvider,
    tx_hash: TxHash,
) -> anyhow::Result<Option<TransactionReceipt>> {
    const DEADLINE: Duration = Duration::from_secs(2);
    let started = std::time::Instant::now();
    let mut delay = Duration::from_millis(20);
    let mut last_error: Option<anyhow::Error> = None;
    loop {
        match fetch_receipt(provider, tx_hash).await {
            Ok(Some(receipt)) => return Ok(Some(receipt)),
            Ok(None) => {}
            Err(e) => last_error = Some(e),
        }
        if started.elapsed() >= DEADLINE {
            break;
        }
        tokio::time::sleep(delay).await;
        delay = (delay + Duration::from_millis(10)).min(Duration::from_millis(50));
    }
    match last_error {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

/// Where we first learned about a leader tx — feed wins when healthy;
/// Alchemy Transfer WS is the fallback (dedup drops the loser).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectSource {
    Feed,
    Alchemy,
}

impl DetectSource {
    fn as_str(self) -> &'static str {
        match self {
            DetectSource::Feed => "feed",
            DetectSource::Alchemy => "alchemy",
        }
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Pure part of [`latency_ms_since_block`] — block timestamps only have
/// 1-second resolution, so a few ms of negative skew right at a second
/// boundary is quantization noise, not a real "arrived before it was
/// mined" — clamped to 0 rather than reported as misleadingly negative
/// latency.
fn latency_ms_from(arrival_ms: i64, block_timestamp_secs: u64) -> i64 {
    let block_ms = (block_timestamp_secs as i64).saturating_mul(1000);
    (arrival_ms - block_ms).max(0)
}

/// "How far behind is our WS feed" (module doc comment / the plan's Layer B
/// section) — wall-clock time between `arrival_ms` (captured the instant the
/// log came off the WS stream, before any RPC round-trip) and the block that
/// actually mined the leader's trade. One extra `eth_getBlockByNumber` per
/// non-dedup'd log — negligible given the roster's real trade volume (see
/// this module's CU reasoning elsewhere).
/// Feed reconnect catch-up (and similar delayed reprocessing) can surface
/// already-mined txs minutes after the block. Those gaps are not live detect
/// latency — omit them so they don't poison p50/p90 on the Latency tab.
const MAX_MEANINGFUL_DETECT_LATENCY_MS: i64 = 60_000;

async fn latency_ms_since_block(
    provider: &chain::HttpProvider,
    block_number: u64,
    arrival_ms: i64,
) -> anyhow::Result<Option<i64>> {
    let Some(block) = provider
        .get_block_by_number(block_number.into(), false)
        .await?
    else {
        return Ok(None);
    };
    let ms = latency_ms_from(arrival_ms, block.header.timestamp);
    if ms > MAX_MEANINGFUL_DETECT_LATENCY_MS {
        return Ok(None);
    }
    Ok(Some(ms))
}

/// Bounded FIFO set of recently-seen tx hashes, so the same transaction never
/// gets classified/RPC'd twice within one WS connection (a fresh connection
/// after a reconnect starts with an empty set — a handful of possible
/// duplicate receipt fetches right after a reconnect is a non-issue, same
/// tradeoff `ingestion::stream_logs`'s reconnect gap already accepts).
struct TxDedup {
    completed: HashSet<B256>,
    in_flight: HashSet<B256>,
    order: VecDeque<B256>,
}

impl TxDedup {
    fn new() -> Self {
        Self {
            completed: HashSet::new(),
            in_flight: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    fn try_begin(&mut self, hash: B256) -> bool {
        if self.completed.contains(&hash) || !self.in_flight.insert(hash) {
            return false;
        }
        true
    }

    fn complete(&mut self, hash: B256) {
        self.in_flight.remove(&hash);
        if !self.completed.insert(hash) {
            return;
        }
        self.order.push_back(hash);
        if self.order.len() > TX_DEDUP_CAP {
            if let Some(old) = self.order.pop_front() {
                self.completed.remove(&old);
            }
        }
    }

    fn abort(&mut self, hash: B256) {
        self.in_flight.remove(&hash);
    }
}

type SharedDedup = std::sync::Arc<std::sync::Mutex<TxDedup>>;
type SharedCluster = std::sync::Arc<std::sync::Mutex<super::cluster::ClusterState>>;

fn lock_dedup(dedup: &SharedDedup) -> std::sync::MutexGuard<'_, TxDedup> {
    dedup.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_cluster(cluster: &SharedCluster) -> std::sync::MutexGuard<'_, super::cluster::ClusterState> {
    cluster.lock().unwrap_or_else(|e| e.into_inner())
}

/// Holds a fast-path `try_begin` claim until send succeeds (`complete`) or the
/// task drops without capital movement (`abort` via [`Drop`]).
struct FastPathDedupHold {
    dedup: SharedDedup,
    hash: B256,
    released: bool,
}

impl FastPathDedupHold {
    fn new(dedup: SharedDedup, hash: B256) -> Self {
        Self {
            dedup,
            hash,
            released: false,
        }
    }

    fn complete(mut self) {
        lock_dedup(&self.dedup).complete(self.hash);
        self.released = true;
    }
}

impl Drop for FastPathDedupHold {
    fn drop(&mut self) {
        if !self.released {
            lock_dedup(&self.dedup).abort(self.hash);
        }
    }
}

/// Solo live buys require `copy_solo_enabled`. Kill remains `entries_allowed`.
fn solo_live_enter_allowed(control: &ControlState) -> bool {
    control.copy_solo_enabled()
}

/// Shared exposure gate for cluster scout (new) vs confirm/scale-in.
fn cluster_exposure_decision(
    size_weth: f64,
    is_confirm: bool,
    has_open_position: bool,
    snapshot: &exposure_entry::ExposureSnapshot,
    limits: &ExposureLimits,
) -> exposure_entry::EntryDecision {
    if is_confirm || has_open_position {
        exposure_entry::check_scale_in_exposure(size_weth, snapshot, limits)
    } else {
        exposure_entry::check_exposure(size_weth, snapshot, limits)
    }
}

/// A session lasting at least this long is a successful reconnect — matches
/// `supervise::HEALTHY_RUN` so backoff (and the disconnect streak) reset.
const FEED_HEALTHY_RUN: Duration = Duration::from_secs(60);

/// Aborts a feed supervisor JoinHandle when `run_connected` returns so the
/// task cannot outlive its receiver and keep reconnecting as an orphan.
struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Re-invoke `run_once` whenever the feed exits with `Err`, with exponential
/// backoff (1s → 2s → 4s → … capped at `max_backoff`). `Ok(())` means the
/// receiver is gone — stop permanently. `is_closed` is a belt-and-suspenders
/// check before sleeping/reconnecting. Holds no channel state itself — the
/// caller keeps an `mpsc::Sender` clone alive so `feed_rx` stays open across
/// disconnects.
async fn supervise_feed_reconnect<F, Fut, C>(
    mut run_once: F,
    mut is_closed: C,
    initial_backoff: Duration,
    max_backoff: Duration,
    healthy_run: Duration,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
    C: FnMut() -> bool,
{
    let mut backoff = initial_backoff;
    let mut consecutive_disconnects: u32 = 0;

    loop {
        let started = tokio::time::Instant::now();
        match run_once().await {
            Ok(()) => {
                tracing::info!("sequencer feed exited cleanly");
                break;
            }
            Err(e) => {
                // Successful prior reconnect/session starts a fresh streak.
                if started.elapsed() >= healthy_run {
                    consecutive_disconnects = 0;
                    backoff = initial_backoff;
                }
                consecutive_disconnects = consecutive_disconnects.saturating_add(1);
                tracing::warn!(
                    ?e,
                    consecutive_disconnects,
                    "sequencer feed disconnected, reconnecting in {}s",
                    backoff.as_secs()
                );
            }
        }

        if is_closed() {
            tracing::info!("sequencer feed supervisor stopping; receiver gone");
            break;
        }

        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(max_backoff);
        tracing::info!("sequencer feed reconnecting");
    }
}

/// One connected WS session's worth of subscribe + process. Returns (falls
/// through to the reconnect loop) on a stream ending or the subscribe call
/// itself failing; never returns `Err` for anything recoverable — every RPC
/// hiccup on a single trade is logged and skipped so one bad receipt fetch
/// never takes down the whole watcher.
#[allow(clippy::too_many_arguments)]
async fn run_connected(
    ws_url: &str,
    rpc: &str,
    weth: Address,
    leaders: &HashMap<Address, crate::types::LeaderConfig>,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &std::sync::Arc<ControlState>,
    registry: &ManagerRegistry,
    factories: std::sync::Arc<Vec<Address>>,
    route_cache: std::sync::Arc<crate::venues::RouteCache>,
    sim_cache: std::sync::Arc<crate::venues::SimStateCache>,
    code_cache: std::sync::Arc<crate::venues::launchpad::CodeCache>,
    family_cache: std::sync::Arc<crate::venues::launchpad::FamilyClassCache>,
    wallet: Option<&(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    heartbeat: &Heartbeat,
    roster_changes: &mut tokio::sync::watch::Receiver<u64>,
    buy_permits: &std::sync::Arc<Semaphore>,
) -> anyhow::Result<()> {
    let provider = chain::ws_provider(ws_url).await?;
    let http = chain::http_provider(rpc)?;
    let topic_addrs: Vec<B256> = leaders.keys().map(|a| a.into_word()).collect();

    let filter_to = Filter::new()
        .event_signature(TRANSFER_TOPIC0)
        .topic2(topic_addrs.clone());
    let filter_from = Filter::new()
        .event_signature(TRANSFER_TOPIC0)
        .topic1(topic_addrs);

    let sub_to = provider.subscribe_logs(&filter_to).await?;
    let sub_from = provider.subscribe_logs(&filter_from).await?;
    let mut stream_to = sub_to.into_stream();
    let mut stream_from = sub_from.into_stream();

    // Sequencer feed is primary detection; Alchemy logs stay as fallback.
    // A supervisor holds a Sender clone so the mpsc channel stays live across
    // feed disconnects; run_feed is re-invoked with exponential backoff.
    // AbortOnDrop stops the supervisor when this connected session ends so it
    // cannot orphan-reconnect after feed_rx is dropped.
    let (mut feed_rx, _feed_supervisor) = if cfg.sequencer_feed_ws.trim().is_empty() {
        (None, AbortOnDrop(None))
    } else {
        let (feed_tx, feed_rx) = tokio::sync::mpsc::channel::<super::feed::FeedTx>(256);
        let feed_ws_url = cfg.sequencer_feed_ws.clone();
        let feed_roster: HashSet<Address> = leaders.keys().copied().collect();
        let feed_sender = feed_tx;
        let closed_tx = feed_sender.clone();
        let handle = tokio::spawn(async move {
            supervise_feed_reconnect(
                || {
                    let url = feed_ws_url.clone();
                    let roster = feed_roster.clone();
                    let tx = feed_sender.clone();
                    async move { super::feed::run_feed(&url, roster, tx).await }
                },
                || closed_tx.is_closed(),
                Duration::from_secs(1),
                Duration::from_secs(30),
                FEED_HEALTHY_RUN,
            )
            .await;
        });
        (Some(feed_rx), AbortOnDrop(Some(handle)))
    };

    let dedup = std::sync::Arc::new(std::sync::Mutex::new(TxDedup::new()));
    let cluster_state = std::sync::Arc::new(std::sync::Mutex::new(super::cluster::ClusterState::new(
        super::cluster::default_config(),
    )));
    let mut hb_tick = tokio::time::interval(HEARTBEAT_TICK);
    hb_tick.tick().await; // consume the immediate first tick
    let mut cluster_expire_tick = tokio::time::interval(Duration::from_secs(5));
    cluster_expire_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    cluster_expire_tick.tick().await;

    loop {
        tokio::select! {
            changed = roster_changes.changed() => {
                if changed.is_ok() {
                    tracing::info!("leader_watcher: roster changed; rebuilding subscriptions");
                }
                return Ok(());
            }
            _ = hb_tick.tick() => {
                heartbeat.beat();
            }
            _ = cluster_expire_tick.tick() => {
                let now_ms = now_unix_ms() as u64;
                let params = control.cluster_params();
                let expired = {
                    let mut cluster_g = lock_cluster(&cluster_state);
                    cluster_g.set_config(params.into());
                    cluster_g.expire_windows(now_ms)
                };
                for (token, window_id) in expired {
                    let row = crate::types::NewClusterEvent {
                        timestamp_ms: now_unix_ms(),
                        token: cluster_event_addrs_lc(token),
                        leader_wallet: "0x0000000000000000000000000000000000000000".into(),
                        leader_handle: None,
                        tx_hash: format!("0x{}", "00".repeat(32)),
                        event_type: "expired".into(),
                        skip_reason: Some(
                            super::cluster::SkipReason::ScoutNotConfirmed.as_str().into(),
                        ),
                        size_eth: None,
                        venue: None,
                        ws_to_broadcast_ms: None,
                        block_lag: None,
                        cluster_window_id: Some(window_id),
                    };
                    persist_cluster_event(store, &row).await;
                }
            }
            feed = async {
                match feed_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => match feed {
                Some(ft) => {
                    heartbeat.beat();
                    route_feed_tx(
                        ft, rpc, &http, weth, leaders, cfg, store, events, control, registry,
                        std::sync::Arc::clone(&factories), std::sync::Arc::clone(&route_cache),
                        std::sync::Arc::clone(&sim_cache), std::sync::Arc::clone(&code_cache),
                        std::sync::Arc::clone(&family_cache), wallet,
                        std::sync::Arc::clone(&dedup), buy_permits,
                        std::sync::Arc::clone(&cluster_state),
                    ).await;
                }
                None => {
                    // Only reachable if the supervisor task dropped its Sender
                    // (process shutdown / panic). Avoid busy-looping on a dead rx.
                    tracing::warn!(
                        "leader_watcher: sequencer feed channel closed unexpectedly; continuing on alchemy logs"
                    );
                    feed_rx = None;
                }
            },
            log = stream_to.next() => match log {
                Some(log) => {
                    heartbeat.beat();
                    handle_log(&log, rpc, &http, weth, leaders, cfg, store, events, control, registry, std::sync::Arc::clone(&factories), std::sync::Arc::clone(&route_cache), std::sync::Arc::clone(&sim_cache), std::sync::Arc::clone(&code_cache), std::sync::Arc::clone(&family_cache), wallet, &dedup, buy_permits).await;
                }
                None => {
                    tracing::warn!("leader_watcher: 'to roster' log stream ended; reconnecting");
                    return Ok(());
                }
            },
            log = stream_from.next() => match log {
                Some(log) => {
                    heartbeat.beat();
                    handle_log(&log, rpc, &http, weth, leaders, cfg, store, events, control, registry, std::sync::Arc::clone(&factories), std::sync::Arc::clone(&route_cache), std::sync::Arc::clone(&sim_cache), std::sync::Arc::clone(&code_cache), std::sync::Arc::clone(&family_cache), wallet, &dedup, buy_permits).await;
                }
                None => {
                    tracing::warn!("leader_watcher: 'from roster' log stream ended; reconnecting");
                    return Ok(());
                }
            },
        }
    }
}

/// Feed hot-path choice after `TxDedup.try_begin` (Option B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(test)]
enum FeedTxHotPath {
    FastPath,
    ReceiptFallback,
}

/// Decode-and-broadcast when `copy_fast_path` + `copy_solo_enabled` and
/// calldata is known. Kill is applied later in buy gates (`entries_allowed`).
fn try_feed_fast_path_decode(
    control: &ControlState,
    to: Option<Address>,
    input: &[u8],
) -> Option<super::feed_decode::DecodedSwap> {
    if !(control.copy_fast_path() && control.copy_solo_enabled()) {
        return None;
    }
    super::feed_decode::try_decode_swap(to, input)
}

#[cfg(test)]
fn classify_feed_tx_hot_path(
    control: &ControlState,
    to: Option<Address>,
    input: &[u8],
) -> FeedTxHotPath {
    if try_feed_fast_path_decode(control, to, input).is_some() {
        FeedTxHotPath::FastPath
    } else {
        FeedTxHotPath::ReceiptFallback
    }
}

/// Single-hop native→token V4 plan from decoded OpenChain router calldata.
/// PoolId is derived from the PoolKey (anti-hardcode verify still holds).
fn route_plan_from_decoded_swap(
    decoded: &super::feed_decode::DecodedSwap,
    chain_id: u64,
    leader_tx: B256,
) -> Option<crate::venues::RoutePlanRecord> {
    use crate::venues::route_plan::{PlanHop, RoutePlan, NATIVE};
    use crate::venues::PoolKey;

    let key = PoolKey {
        currency0: format!("{NATIVE:#x}"),
        currency1: format!("{:#x}", decoded.token),
        fee: decoded.fee,
        tick_spacing: decoded.tick_spacing,
        hooks: format!("{:#x}", decoded.hooks),
    };
    let pool_id = key.derive_pool_id()?;
    let hop = PlanHop::v4(NATIVE, decoded.token, &key, pool_id)?;
    let plan = RoutePlan::new(vec![hop]).ok()?;
    plan.verify().ok()?;
    Some(crate::venues::RoutePlanRecord::new(
        plan, chain_id, leader_tx, None,
    ))
}

/// Testable post-dedup branch: calls exactly one of the two hooks.
/// Returns `Some(ws_to_broadcast_ms)` when the fast path fires.
#[cfg(test)]
async fn run_feed_tx_after_dedup<R, F>(
    control: &ControlState,
    to: Option<Address>,
    input: &[u8],
    arrival_ms: i64,
    mut on_receipt: R,
    mut on_fast_path: F,
) -> Option<i64>
where
    R: FnMut(),
    F: FnMut(&super::feed_decode::DecodedSwap, i64) -> i64,
{
    match try_feed_fast_path_decode(control, to, input) {
        Some(decoded) => {
            let ws_to_broadcast_ms = now_unix_ms().saturating_sub(arrival_ms);
            Some(on_fast_path(&decoded, ws_to_broadcast_ms))
        }
        None => {
            on_receipt();
            None
        }
    }
}

const V4_FAST_ENTERED: &str = "v4_fast_entered";

/// Testable cluster-first fan-out decision (dedup arbitration + event shape).
/// Production wiring in [`route_feed_tx`] persists `route.event_type` and
/// executes Scout/Confirm via the shared V4 live-enter helpers.
#[derive(Debug, Clone)]
struct ClusterFeedRoute {
    /// Empty when this tx is not a cluster-wallet path (solo-only).
    event_type: &'static str,
    skip_reason: Option<String>,
    decision: Option<super::cluster::ClusterDecision>,
    /// Solo-copy may call `try_begin` on this hash after this route returns.
    solo_may_claim: bool,
    window_id: Option<String>,
    token: Address,
    size_eth: Option<f64>,
    venue: Option<&'static str>,
}

fn is_cluster_signal_wallet(wallet: Address) -> bool {
    wallet == super::cluster::YODA || wallet == super::cluster::NEO
}

fn cluster_decode_skip_reason(to: Option<Address>, input: &[u8]) -> super::cluster::SkipReason {
    use super::feed_decode::{KNOWN_ROUTER, SWAP_SELECTOR};
    if to == Some(KNOWN_ROUTER) && input.len() >= 4 && input[0..4] == SWAP_SELECTOR {
        super::cluster::SkipReason::DecodeFailed
    } else {
        super::cluster::SkipReason::UnknownSelector
    }
}

/// Cluster-first TxDedup arbitration for a feed tx from a (possible) cluster wallet.
///
/// - Cluster enabled + signal wallet + cluster-signal-eligible role: `try_begin` →
///   decide → leave hash in-flight on Scout/Confirm (caller completes after
///   successful enter, aborts on failure); `abort` on skip (solo may still claim).
/// - Cluster enabled + signal wallet + wrong `copy_role`: skip `wrong_copy_role`
///   without claiming dedup or calling `on_signal` (windows stay clean; solo may claim).
/// - Cluster disabled + signal wallet: observation `trigger` row, no dedup claim.
/// - Non-cluster wallet: no-op (`solo_may_claim`).
#[allow(clippy::too_many_arguments)]
fn route_cluster_feed_signal(
    from: Address,
    tx_hash: B256,
    control: &ControlState,
    dedup: &mut TxDedup,
    cluster: &mut super::cluster::ClusterState,
    decoded: Option<&super::feed_decode::DecodedSwap>,
    size_eth: f64,
    venue: &'static str,
    timestamp_ms: u64,
    has_position: bool,
    decode_skip: Option<super::cluster::SkipReason>,
    cluster_role_ok: bool,
) -> ClusterFeedRoute {
    if !is_cluster_signal_wallet(from) {
        return ClusterFeedRoute {
            event_type: "",
            skip_reason: None,
            decision: None,
            solo_may_claim: true,
            window_id: None,
            token: Address::ZERO,
            size_eth: None,
            venue: None,
        };
    }

    if !control.copy_cluster_enabled() {
        let token = decoded.map(|d| d.token).unwrap_or(Address::ZERO);
        return ClusterFeedRoute {
            event_type: "trigger",
            skip_reason: None,
            decision: None,
            solo_may_claim: true,
            window_id: cluster.window_id(token).map(str::to_owned),
            token,
            size_eth: (size_eth > 0.0).then_some(size_eth),
            venue: Some(venue),
        };
    }

    if !cluster_role_ok {
        let token = decoded.map(|d| d.token).unwrap_or(Address::ZERO);
        return ClusterFeedRoute {
            event_type: "skip",
            skip_reason: Some(
                super::cluster::SkipReason::WrongCopyRole.as_str().to_owned(),
            ),
            decision: Some(super::cluster::ClusterDecision::Skip {
                reason: super::cluster::SkipReason::WrongCopyRole,
            }),
            solo_may_claim: true,
            window_id: cluster.window_id(token).map(str::to_owned),
            token,
            size_eth: (size_eth > 0.0).then_some(size_eth),
            venue: Some(venue),
        };
    }

    if !dedup.try_begin(tx_hash) {
        let token = decoded.map(|d| d.token).unwrap_or(Address::ZERO);
        return ClusterFeedRoute {
            event_type: "skip",
            skip_reason: Some(super::cluster::SkipReason::DedupBusy.as_str().to_owned()),
            decision: Some(super::cluster::ClusterDecision::Skip {
                reason: super::cluster::SkipReason::DedupBusy,
            }),
            solo_may_claim: false,
            window_id: cluster.window_id(token).map(str::to_owned),
            token,
            size_eth: (size_eth > 0.0).then_some(size_eth),
            venue: Some(venue),
        };
    }

    if let Some(reason) = decode_skip {
        dedup.abort(tx_hash);
        return ClusterFeedRoute {
            event_type: "skip",
            skip_reason: Some(reason.as_str().to_owned()),
            decision: Some(super::cluster::ClusterDecision::Skip { reason }),
            solo_may_claim: true,
            window_id: None,
            token: Address::ZERO,
            size_eth: (size_eth > 0.0).then_some(size_eth),
            venue: Some(venue),
        };
    }

    let token = decoded.map(|d| d.token).unwrap_or(Address::ZERO);
    // Our own scout window must not trip AlreadyPositioned before Confirm.
    let has_position = has_position && !cluster.has_window(token);
    let decision = cluster.on_signal(
        from,
        token,
        size_eth,
        venue,
        timestamp_ms,
        decoded.cloned(),
        control,
        has_position,
    );
    let window_id = cluster.window_id(token).map(str::to_owned);

    match &decision {
        super::cluster::ClusterDecision::Scout { size_eth: scout, .. } => {
            // Keep try_begin held until enter succeeds (complete) or fails (abort).
            ClusterFeedRoute {
                event_type: "scout_entered",
                skip_reason: None,
                decision: Some(decision.clone()),
                solo_may_claim: false,
                window_id,
                token,
                size_eth: Some(*scout),
                venue: Some(venue),
            }
        }
        super::cluster::ClusterDecision::Confirm {
            add_size_eth: add, ..
        } => {
            ClusterFeedRoute {
                event_type: "confirm_entered",
                skip_reason: None,
                decision: Some(decision.clone()),
                solo_may_claim: false,
                window_id,
                token,
                size_eth: Some(*add),
                venue: Some(venue),
            }
        }
        super::cluster::ClusterDecision::Skip { reason } => {
            dedup.abort(tx_hash);
            ClusterFeedRoute {
                event_type: "skip",
                skip_reason: Some(reason.as_str().to_owned()),
                decision: Some(decision.clone()),
                solo_may_claim: true,
                window_id,
                token,
                size_eth: (size_eth > 0.0).then_some(size_eth),
                venue: Some(venue),
            }
        }
    }
}

fn cluster_event_addrs_lc(addr: Address) -> String {
    format!("{addr:#x}").to_ascii_lowercase()
}

fn cluster_event_hash_lc(hash: B256) -> String {
    format!("{hash:#x}").to_ascii_lowercase()
}

fn new_cluster_event_row(
    route: &ClusterFeedRoute,
    from: Address,
    leader_handle: Option<String>,
    tx_hash: B256,
    timestamp_ms: i64,
    ws_to_broadcast_ms: Option<i64>,
) -> crate::types::NewClusterEvent {
    crate::types::NewClusterEvent {
        timestamp_ms,
        token: cluster_event_addrs_lc(route.token),
        leader_wallet: cluster_event_addrs_lc(from),
        leader_handle,
        tx_hash: cluster_event_hash_lc(tx_hash),
        event_type: route.event_type.to_owned(),
        skip_reason: route.skip_reason.clone(),
        size_eth: route.size_eth,
        venue: route.venue.map(|v| v.to_owned()),
        ws_to_broadcast_ms,
        block_lag: None,
        cluster_window_id: route.window_id.clone(),
    }
}

async fn persist_cluster_event(store: &Store, event: &crate::types::NewClusterEvent) {
    if let Err(e) = store.insert_cluster_event(event).await {
        tracing::warn!(
            event_type = %event.event_type,
            tx = %event.tx_hash,
            ?e,
            "failed to persist cluster_event"
        );
    }
}

/// Persist a cluster skip row with an explicit skip_reason string.
#[allow(clippy::too_many_arguments)]
async fn persist_cluster_skip(
    store: &Store,
    token: Address,
    leader_wallet: Address,
    leader_handle: Option<String>,
    tx_hash: B256,
    timestamp_ms: i64,
    skip_reason: &str,
    size_eth: Option<f64>,
    venue: Option<&str>,
    window_id: Option<String>,
    ws_to_broadcast_ms: Option<i64>,
) {
    let row = crate::types::NewClusterEvent {
        timestamp_ms,
        token: cluster_event_addrs_lc(token),
        leader_wallet: cluster_event_addrs_lc(leader_wallet),
        leader_handle,
        tx_hash: cluster_event_hash_lc(tx_hash),
        event_type: "skip".into(),
        skip_reason: Some(skip_reason.to_owned()),
        size_eth,
        venue: venue.map(|v| v.to_owned()),
        ws_to_broadcast_ms,
        block_lag: None,
        cluster_window_id: window_id,
    };
    persist_cluster_event(store, &row).await;
}

/// After a cluster claim: abort TxDedup, roll back the window entry, persist skip.
#[allow(clippy::too_many_arguments)]
async fn abort_cluster_claim(
    store: &Store,
    dedup: &SharedDedup,
    cluster: &SharedCluster,
    tx_hash: B256,
    wallet: Address,
    token: Address,
    leader_handle: Option<String>,
    timestamp_ms: i64,
    skip_reason: &str,
    size_eth: Option<f64>,
    venue: Option<&str>,
    window_id: Option<String>,
    ws_to_broadcast_ms: Option<i64>,
) {
    {
        lock_dedup(dedup).abort(tx_hash);
        lock_cluster(cluster).forget_entry(wallet, token);
    }
    persist_cluster_skip(
        store,
        token,
        wallet,
        leader_handle,
        tx_hash,
        timestamp_ms,
        skip_reason,
        size_eth,
        venue,
        window_id,
        ws_to_broadcast_ms,
    )
    .await;
}

/// Confirm scale-in only when we already hold an open position for the token.
///
/// TODO(cluster): Confirm can race scout inclusion — Neo may decide Confirm
/// while Yoda's scout tx is still pending inclusion / DB open-row. Prefer
/// [`SkipReason::ScoutNotConfirmed`] and do **not** forget the scout window
/// (see confirm path in [`handle_cluster_entry`]).
fn cluster_confirm_open_position_id(open_position_ids: &[i64]) -> Result<i64, &'static str> {
    open_position_ids
        .first()
        .copied()
        .ok_or(super::cluster::SkipReason::ScoutNotConfirmed.as_str())
}

#[allow(clippy::too_many_arguments)]
async fn route_feed_tx(
    ft: super::feed::FeedTx,
    rpc: &str,
    http: &chain::HttpProvider,
    weth: Address,
    leaders: &HashMap<Address, crate::types::LeaderConfig>,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &std::sync::Arc<ControlState>,
    registry: &ManagerRegistry,
    factories: std::sync::Arc<Vec<Address>>,
    route_cache: std::sync::Arc<crate::venues::RouteCache>,
    sim_cache: std::sync::Arc<crate::venues::SimStateCache>,
    code_cache: std::sync::Arc<crate::venues::launchpad::CodeCache>,
    family_cache: std::sync::Arc<crate::venues::launchpad::FamilyClassCache>,
    wallet: Option<&(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    dedup: SharedDedup,
    buy_permits: &std::sync::Arc<Semaphore>,
    cluster: SharedCluster,
) {
    let arrival_ms = now_unix_ms();
    let leader_addr = ft.from;
    if !leaders.contains_key(&leader_addr) && !is_cluster_signal_wallet(leader_addr) {
        return;
    }

    if is_cluster_signal_wallet(leader_addr) {
        let decoded = super::feed_decode::try_decode_swap(ft.to, &ft.input);
        let (size_eth, venue, decode_skip) = match &decoded {
            Some(d) => (
                wei_to_ether(u128::try_from(d.amount_in_wei).unwrap_or(u128::MAX)),
                "v4",
                None,
            ),
            None => (
                0.0,
                "unknown",
                Some(cluster_decode_skip_reason(ft.to, &ft.input)),
            ),
        };
        let token = decoded.as_ref().map(|d| d.token).unwrap_or(Address::ZERO);
        let token_str = cluster_event_addrs_lc(token);
        let store_has = if token != Address::ZERO {
            store
                .has_open_position_for_token(&token_str)
                .await
                .unwrap_or(false)
        } else {
            false
        };
        let route = {
            let mut dedup_g = lock_dedup(&dedup);
            let mut cluster_g = lock_cluster(&cluster);
            // Live sync from control (in-memory only) before on_signal.
            cluster_g.set_config(control.cluster_params().into());
            route_cluster_feed_signal(
                leader_addr,
                ft.tx_hash,
                control,
                &mut dedup_g,
                &mut cluster_g,
                decoded.as_ref(),
                size_eth,
                venue,
                arrival_ms as u64,
                store_has,
                // Observation mode still logs even when decode fails; only the
                // enabled path uses decode_skip (try_begin already claimed).
                if control.copy_cluster_enabled() {
                    decode_skip
                } else {
                    None
                },
                leaders
                    .get(&leader_addr)
                    .map(|l| l.is_cluster_signal_eligible())
                    .unwrap_or(false),
            )
        };

        if route.event_type == "skip" || route.event_type == "trigger" {
            let handle = leaders.get(&leader_addr).map(|l| l.handle.clone());
            let row = new_cluster_event_row(
                &route,
                leader_addr,
                handle,
                ft.tx_hash,
                arrival_ms,
                None,
            );
            persist_cluster_event(store, &row).await;
        }

        if !route.solo_may_claim {
            // Scout / Confirm / dedup-busy: do not fall through to solo.
            if let Some(decision) = route.decision {
                match decision {
                    super::cluster::ClusterDecision::Scout {
                        token,
                        size_eth,
                        pool_key: _,
                    }
                    | super::cluster::ClusterDecision::Confirm {
                        token,
                        add_size_eth: size_eth,
                        pool_key: _,
                    } => {
                        let leader_handle = leaders.get(&leader_addr).map(|l| l.handle.clone());
                        let window_id = route.window_id.clone();
                        let Some(decoded) = decoded else {
                            abort_cluster_claim(
                                store,
                                &dedup,
                                &cluster,
                                ft.tx_hash,
                                leader_addr,
                                token,
                                leader_handle,
                                arrival_ms,
                                "decoded_none",
                                Some(size_eth),
                                Some(venue),
                                window_id,
                                None,
                            )
                            .await;
                            return;
                        };
                        let Some(leader) = leaders.get(&leader_addr).cloned() else {
                            tracing::warn!(
                                %leader_addr,
                                "cluster enter skipped: wallet not in leader roster"
                            );
                            abort_cluster_claim(
                                store,
                                &dedup,
                                &cluster,
                                ft.tx_hash,
                                leader_addr,
                                token,
                                None,
                                arrival_ms,
                                "roster_miss",
                                Some(size_eth),
                                Some(venue),
                                window_id,
                                None,
                            )
                            .await;
                            return;
                        };
                        let is_confirm = matches!(route.event_type, "confirm_entered");
                        let permit = match std::sync::Arc::clone(buy_permits).try_acquire_owned() {
                            Ok(permit) => permit,
                            Err(_) => {
                                tracing::warn!(
                                    tx = %ft.tx_hash,
                                    "cluster buy skipped: copytrade buy worker limit reached"
                                );
                                abort_cluster_claim(
                                    store,
                                    &dedup,
                                    &cluster,
                                    ft.tx_hash,
                                    leader_addr,
                                    token,
                                    Some(leader.handle.clone()),
                                    arrival_ms,
                                    "buy_worker_limit",
                                    Some(size_eth),
                                    Some(venue),
                                    window_id,
                                    None,
                                )
                                .await;
                                return;
                            }
                        };
                        let cfg = cfg.clone();
                        let store = store.clone();
                        let events = events.clone();
                        let control = std::sync::Arc::clone(control);
                        let registry = registry.clone();
                        let wallet = wallet.cloned();
                        let tx_hash = ft.tx_hash;
                        let leader_tx_to = ft.to;
                        let event_type = route.event_type;
                        let dedup = std::sync::Arc::clone(&dedup);
                        let cluster = std::sync::Arc::clone(&cluster);
                        tokio::spawn(async move {
                            let _permit = permit;
                            handle_cluster_entry(
                                decoded,
                                leader,
                                leader_addr,
                                cfg,
                                store,
                                events,
                                control,
                                registry,
                                wallet,
                                arrival_ms,
                                tx_hash,
                                leader_tx_to,
                                token,
                                size_eth,
                                is_confirm,
                                event_type,
                                window_id,
                                dedup,
                                cluster,
                            )
                            .await;
                        });
                    }
                    super::cluster::ClusterDecision::Skip { .. } => {}
                }
            }
            return;
        }
        // Skip / observation: fall through to solo when allowed.
    }

    handle_feed_tx(
        ft, rpc, http, weth, leaders, cfg, store, events, control, registry, factories,
        route_cache, sim_cache, code_cache, family_cache, wallet, &dedup, buy_permits,
    )
    .await;
}

/// Cluster scout/confirm entry — reuses V4 fast-path plan + live enter / ConfirmAdd.
/// Not gated by `copy_fast_path` (cluster enabled is the gate; kill via entries_allowed).
/// Completes TxDedup only after successful enter; aborts + forgets window on any failure.
#[allow(clippy::too_many_arguments)]
async fn handle_cluster_entry(
    decoded: super::feed_decode::DecodedSwap,
    leader: crate::types::LeaderConfig,
    leader_addr: Address,
    mut cfg: Config,
    store: Store,
    events: broadcast::Sender<String>,
    control: std::sync::Arc<ControlState>,
    registry: ManagerRegistry,
    wallet: Option<(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    arrival_ms: i64,
    tx_hash: TxHash,
    leader_tx_to: Option<Address>,
    token: Address,
    size_eth: f64,
    is_confirm: bool,
    event_type: &'static str,
    window_id: Option<String>,
    dedup: SharedDedup,
    cluster: SharedCluster,
) {
    let token_str = cluster_event_addrs_lc(token);
    let leader_handle = Some(leader.handle.clone());
    if !leader.is_cluster_signal_eligible() {
        abort_cluster_claim(
            &store,
            &dedup,
            &cluster,
            tx_hash,
            leader_addr,
            token,
            leader_handle.clone(),
            arrival_ms,
            super::cluster::SkipReason::WrongCopyRole.as_str(),
            Some(size_eth),
            Some("v4"),
            window_id.clone(),
            None,
        )
        .await;
        return;
    }
    if size_eth <= 0.0 {
        abort_cluster_claim(
            &store,
            &dedup,
            &cluster,
            tx_hash,
            leader_addr,
            token,
            leader_handle,
            arrival_ms,
            "invalid_size",
            Some(size_eth),
            Some("v4"),
            window_id,
            None,
        )
        .await;
        return;
    }
    if !control.entries_allowed() {
        abort_cluster_claim(
            &store,
            &dedup,
            &cluster,
            tx_hash,
            leader_addr,
            token,
            leader_handle,
            arrival_ms,
            super::cluster::SkipReason::KillSwitch.as_str(),
            Some(size_eth),
            Some("v4"),
            window_id,
            None,
        )
        .await;
        return;
    }
    if !control.copy_allow_v4() {
        abort_cluster_claim(
            &store,
            &dedup,
            &cluster,
            tx_hash,
            leader_addr,
            token,
            leader_handle,
            arrival_ms,
            "v4_disabled",
            Some(size_eth),
            Some("v4"),
            window_id,
            None,
        )
        .await;
        return;
    }

    let Some(record) = route_plan_from_decoded_swap(&decoded, cfg.chain_id, tx_hash) else {
        tracing::warn!(%tx_hash, token = %token_str, "cluster: failed to build route plan");
        abort_cluster_claim(
            &store,
            &dedup,
            &cluster,
            tx_hash,
            leader_addr,
            token,
            leader_handle,
            arrival_ms,
            super::cluster::SkipReason::DecodeFailed.as_str(),
            Some(size_eth),
            Some("v4"),
            window_id,
            None,
        )
        .await;
        return;
    };

    // Shared ExposureLimits with solo/fast path — abort claim on fail.
    let (_, snapshot) = execution::exposure_snapshot_for(&store, &token_str).await;
    let open_ids = store
        .open_position_ids_for_token(&token_str)
        .await
        .unwrap_or_default();
    let limits = ExposureLimits::from_control(&control, &cfg);
    if let exposure_entry::EntryDecision::Skip(_) = cluster_exposure_decision(
        size_eth,
        is_confirm,
        !open_ids.is_empty(),
        &snapshot,
        &limits,
    ) {
        abort_cluster_claim(
            &store,
            &dedup,
            &cluster,
            tx_hash,
            leader_addr,
            token,
            leader_handle.clone(),
            arrival_ms,
            super::cluster::SkipReason::ExposureLimit.as_str(),
            Some(size_eth),
            Some("v4"),
            window_id.clone(),
            None,
        )
        .await;
        return;
    }

    if is_confirm {
        let position_id = match cluster_confirm_open_position_id(&open_ids) {
            Ok(id) => id,
            Err(reason) => {
                // Confirm raced scout inclusion: abort dedup + persist skip, but
                // do NOT forget_entry — that would drop Neo's tentative confirm
                // and can clear the scout window if it was the last remaining entry
                // after a concurrent scout failure.
                tracing::warn!(
                    token = %token_str,
                    "cluster confirm: scout position not visible yet; skipping without forgetting window"
                );
                lock_dedup(&dedup).abort(tx_hash);
                persist_cluster_skip(
                    &store,
                    token,
                    leader_addr,
                    leader_handle,
                    tx_hash,
                    arrival_ms,
                    reason,
                    Some(size_eth),
                    Some("v4"),
                    window_id,
                    None,
                )
                .await;
                return;
            }
        };
        let weth_in_wei = super::weth_to_wei(size_eth);
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<bool>();
        let sent = registry.try_send(
            position_id,
            execution::ManagerCommand::ConfirmAdd {
                weth_in_wei,
                reply: reply_tx,
            },
        );
        let ws_to_broadcast_ms = now_unix_ms().saturating_sub(arrival_ms);
        if !sent {
            abort_cluster_claim(
                &store,
                &dedup,
                &cluster,
                tx_hash,
                leader_addr,
                token,
                leader_handle,
                arrival_ms,
                "confirm_add_not_sent",
                Some(size_eth),
                Some("v4"),
                window_id,
                Some(ws_to_broadcast_ms),
            )
            .await;
            return;
        }
        let ok = matches!(
            tokio::time::timeout(Duration::from_secs(15), reply_rx).await,
            Ok(Ok(true))
        );
        tracing::info!(
            token = %token_str,
            position = position_id,
            ok,
            size_eth,
            "cluster confirm add"
        );
        let _ = leader_tx_to;
        if ok {
            lock_dedup(&dedup).complete(tx_hash);
            let row = crate::types::NewClusterEvent {
                timestamp_ms: arrival_ms,
                token: token_str,
                leader_wallet: leader.address.to_ascii_lowercase(),
                leader_handle,
                tx_hash: cluster_event_hash_lc(tx_hash),
                event_type: "confirm_entered".into(),
                skip_reason: None,
                size_eth: Some(size_eth),
                venue: Some("v4".into()),
                ws_to_broadcast_ms: Some(ws_to_broadcast_ms),
                block_lag: None,
                cluster_window_id: window_id,
            };
            persist_cluster_event(&store, &row).await;
        } else {
            abort_cluster_claim(
                &store,
                &dedup,
                &cluster,
                tx_hash,
                leader_addr,
                token,
                leader_handle,
                arrival_ms,
                "confirm_add_failed",
                Some(size_eth),
                Some("v4"),
                window_id,
                Some(ws_to_broadcast_ms),
            )
            .await;
        }
        return;
    }

    let dispatch = decide_v4_live_dispatch(
        control.mode(),
        true,
        true,
        wallet.is_some(),
        V4_EXECUTION_UNSUPPORTED,
    );
    match dispatch {
        V4LiveDispatch::EnterLive => {
            let Some((hw, nonce)) = wallet.as_ref() else {
                unreachable!("EnterLive requires a wallet");
            };
            cfg.copy_safety_gate = false;
            let gate_fill = execution::paper::Fill {
                tokens: 0.0,
                weth: size_eth,
                price_weth_per_token: 0.0,
                haircut_bps: 0,
                ok: true,
                tx_hash: None,
                gas_weth: None,
            };
            let cluster_params = control.cluster_params();
            let peer_wallet = if leader_addr == super::cluster::NEO {
                format!("{:#x}", super::cluster::YODA).to_ascii_lowercase()
            } else {
                format!("{:#x}", super::cluster::NEO).to_ascii_lowercase()
            };
            let entry_leader = execution::EntryLeader {
                address: &leader.address,
                exit_policy: "cluster_hold",
                personal_tp_mult: Some(cluster_params.tp_mult),
                personal_tp_pct: Some(cluster_params.tp_pct),
                max_hold_secs: Some(cluster_params.max_hold_secs),
                stop_loss_enabled: false,
                cluster_peer_wallet: Some(peer_wallet.as_str()),
            };
            let ws_to_broadcast_ms = now_unix_ms().saturating_sub(arrival_ms);
            match execution::copy_v4_live_enter(
                &token_str,
                entry_leader,
                &record,
                &gate_fill,
                &cfg,
                &store,
                &events,
                &control,
                &registry,
                hw,
                nonce,
                arrival_ms,
            )
            .await
            {
                Ok((position_id, _ws_to_tx_sent_ms)) => {
                    tracing::info!(
                        position = position_id,
                        token = %token_str,
                        size_eth,
                        event_type,
                        "cluster V4 live enter ok"
                    );
                    lock_dedup(&dedup).complete(tx_hash);
                    let row = crate::types::NewClusterEvent {
                        timestamp_ms: arrival_ms,
                        token: token_str,
                        leader_wallet: leader.address.to_ascii_lowercase(),
                        leader_handle,
                        tx_hash: cluster_event_hash_lc(tx_hash),
                        event_type: event_type.into(),
                        skip_reason: None,
                        size_eth: Some(size_eth),
                        venue: Some("v4".into()),
                        ws_to_broadcast_ms: Some(ws_to_broadcast_ms),
                        block_lag: None,
                        cluster_window_id: window_id,
                    };
                    persist_cluster_event(&store, &row).await;
                }
                Err(err) => {
                    let (reason, _) = classify_v4_entry_error(&err);
                    tracing::warn!(
                        token = %token_str,
                        %tx_hash,
                        reason,
                        ?err,
                        "cluster V4 live enter failed"
                    );
                    abort_cluster_claim(
                        &store,
                        &dedup,
                        &cluster,
                        tx_hash,
                        leader_addr,
                        token,
                        leader_handle,
                        arrival_ms,
                        reason,
                        Some(size_eth),
                        Some("v4"),
                        window_id,
                        Some(ws_to_broadcast_ms),
                    )
                    .await;
                }
            }
        }
        other => {
            let reason = if matches!(other, V4LiveDispatch::ProposeConfirm) {
                "live_dispatch_propose_confirm"
            } else {
                "live_dispatch_refused"
            };
            tracing::warn!(
                refused = matches!(other, V4LiveDispatch::Refuse { .. }),
                propose = matches!(other, V4LiveDispatch::ProposeConfirm),
                "cluster enter refused by live dispatch"
            );
            abort_cluster_claim(
                &store,
                &dedup,
                &cluster,
                tx_hash,
                leader_addr,
                token,
                leader_handle,
                arrival_ms,
                reason,
                Some(size_eth),
                Some("v4"),
                window_id,
                None,
            )
            .await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_feed_tx(
    ft: super::feed::FeedTx,
    rpc: &str,
    http: &chain::HttpProvider,
    weth: Address,
    leaders: &HashMap<Address, crate::types::LeaderConfig>,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &std::sync::Arc<ControlState>,
    registry: &ManagerRegistry,
    factories: std::sync::Arc<Vec<Address>>,
    route_cache: std::sync::Arc<crate::venues::RouteCache>,
    sim_cache: std::sync::Arc<crate::venues::SimStateCache>,
    code_cache: std::sync::Arc<crate::venues::launchpad::CodeCache>,
    family_cache: std::sync::Arc<crate::venues::launchpad::FamilyClassCache>,
    wallet: Option<&(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    dedup: &SharedDedup,
    buy_permits: &std::sync::Arc<Semaphore>,
) {
    let arrival_ms = now_unix_ms();
    let leader_addr = ft.from;
    let Some(leader) = leaders.get(&leader_addr) else {
        return;
    };
    // Solo OFF / wrong copy_role must refuse feed/receipt solo enters;
    // kill stays on entries_allowed.
    if !solo_live_enter_allowed(control) || !leader.is_solo_eligible() {
        return;
    }
    let tx_hash = ft.tx_hash;
    if !lock_dedup(dedup).try_begin(tx_hash) {
        return;
    }

    // Option B: decode known router calldata and broadcast before receipt.
    // Keep TxDedup in-flight until buy send (or abort on worker limit / skip).
    if let Some(decoded) = try_feed_fast_path_decode(control, ft.to, &ft.input) {
        let Some(leader) = leaders.get(&leader_addr).cloned() else {
            lock_dedup(dedup).abort(tx_hash);
            return;
        };
        let permit = match std::sync::Arc::clone(buy_permits).try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                tracing::warn!(%tx_hash, "fast-path buy skipped: copytrade buy worker limit reached");
                lock_dedup(dedup).abort(tx_hash);
                return;
            }
        };
        let cfg = cfg.clone();
        let store = store.clone();
        let events = events.clone();
        let control = std::sync::Arc::clone(control);
        let registry = registry.clone();
        let wallet = wallet.cloned();
        let leader_tx_to = ft.to;
        let dedup = std::sync::Arc::clone(dedup);
        tokio::spawn(async move {
            let _permit = permit;
            handle_fast_path_buy(
                decoded,
                leader,
                cfg,
                store,
                events,
                control,
                registry,
                wallet,
                arrival_ms,
                tx_hash,
                leader_tx_to,
                dedup,
            )
            .await;
        });
        return;
    }

    let receipt = match fetch_receipt_aggressive(http, tx_hash).await {
        Ok(Some(r)) => {
            lock_dedup(dedup).complete(tx_hash);
            r
        }
        Ok(None) => {
            lock_dedup(dedup).abort(tx_hash);
            tracing::debug!(%tx_hash, "feed tx receipt not found after aggressive race; allowing alchemy retry");
            return;
        }
        Err(e) => {
            lock_dedup(dedup).abort(tx_hash);
            tracing::debug!(%tx_hash, ?e, "feed tx receipt fetch failed; allowing alchemy retry");
            return;
        }
    };
    let feed_to_receipt_ms = now_unix_ms().saturating_sub(arrival_ms);
    tracing::debug!(%tx_hash, feed_to_receipt_ms, "feed detection got receipt");
    dispatch_leader_receipt(
        rpc,
        http,
        weth,
        leaders,
        cfg,
        store,
        events,
        control,
        registry,
        factories,
        route_cache,
        sim_cache,
        code_cache,
        family_cache,
        wallet,
        buy_permits,
        receipt,
        leader_addr,
        tx_hash,
        arrival_ms,
        DetectSource::Feed,
    )
    .await;
}

/// Fast-path buy: gates + RoutePlan from calldata + live enter (no receipt /
/// observe_v4 / sim). Inclusion wait happens inside `copy_v4_live_enter`;
/// `ws_to_broadcast_ms` is stamped at the send attempt boundary.
#[allow(clippy::too_many_arguments)]
async fn handle_fast_path_buy(
    decoded: super::feed_decode::DecodedSwap,
    leader: crate::types::LeaderConfig,
    mut cfg: Config,
    store: Store,
    events: broadcast::Sender<String>,
    control: std::sync::Arc<ControlState>,
    registry: ManagerRegistry,
    wallet: Option<(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    arrival_ms: i64,
    tx_hash: TxHash,
    leader_tx_to: Option<Address>,
    dedup: SharedDedup,
) {
    // Abort on drop unless we complete after a capital-moving send.
    let dedup_hold = FastPathDedupHold::new(dedup, tx_hash);

    if !solo_live_enter_allowed(&control) {
        return;
    }

    let token_str = format!("{:#x}", decoded.token).to_ascii_lowercase();
    let leader_size_weth = wei_to_ether(
        u128::try_from(decoded.amount_in_wei).unwrap_or(u128::MAX),
    );
    if leader_size_weth <= 0.0 || leader_size_weth < leader.min_buy_weth {
        return;
    }
    if !leader.is_solo_eligible() {
        return;
    }

    let Some(record) = route_plan_from_decoded_swap(&decoded, cfg.chain_id, tx_hash) else {
        tracing::warn!(%tx_hash, token = %token_str, "fast path: failed to build route plan from calldata");
        return;
    };

    let ws_to_decision_ms = now_unix_ms().saturating_sub(arrival_ms);

    // Cheap in-memory gates (kill / venue allow) before DB work.
    if !control.entries_allowed() {
        let _ = record_fast_path_trade(
            &store,
            &leader,
            &token_str,
            leader_size_weth,
            tx_hash,
            arrival_ms,
            ws_to_decision_ms,
            None,
            "killed",
            false,
            None,
            None,
            Some(&record),
            leader_tx_to,
        )
        .await;
        return;
    }
    if !control.copy_allow_v4() {
        let _ = record_fast_path_trade(
            &store,
            &leader,
            &token_str,
            leader_size_weth,
            tx_hash,
            arrival_ms,
            ws_to_decision_ms,
            None,
            V4_DISABLED,
            false,
            None,
            None,
            Some(&record),
            leader_tx_to,
        )
        .await;
        return;
    }

    // Portfolio gates (DB reads only — no chain RPC).
    let exposure_fut = execution::exposure_snapshot_for(&store, &token_str);
    let reentry_fut = reentry_gate(&store, &token_str, &leader);
    let open_ids_fut = store.open_position_ids_for_leader_token(&token_str, &leader.address);
    let ((_, snapshot), reentry_reason, open_ids_result) =
        tokio::join!(exposure_fut, reentry_fut, open_ids_fut);
    let open_ids = open_ids_result.unwrap_or_default();
    let limits = ExposureLimits::from_control(&control, &cfg);
    let exposure = if open_ids.is_empty() {
        exposure_entry::check_exposure(leader.size_weth, &snapshot, &limits)
    } else {
        exposure_entry::check_scale_in_exposure(leader.size_weth, &snapshot, &limits)
    };
    if let exposure_entry::EntryDecision::Skip(reason) = exposure {
        let _ = record_fast_path_trade(
            &store,
            &leader,
            &token_str,
            leader_size_weth,
            tx_hash,
            arrival_ms,
            ws_to_decision_ms,
            None,
            reason,
            false,
            None,
            None,
            Some(&record),
            leader_tx_to,
        )
        .await;
        return;
    }
    if let Some(reason) = reentry_reason {
        let _ = record_fast_path_trade(
            &store,
            &leader,
            &token_str,
            leader_size_weth,
            tx_hash,
            arrival_ms,
            ws_to_decision_ms,
            None,
            reason,
            false,
            None,
            None,
            Some(&record),
            leader_tx_to,
        )
        .await;
        return;
    }

    // Scale-in into an existing open position — no new broadcast.
    if let Some(&position_id) = open_ids.first() {
        if let Some(trade_id) = record_fast_path_trade(
            &store,
            &leader,
            &token_str,
            leader_size_weth,
            tx_hash,
            arrival_ms,
            ws_to_decision_ms,
            None,
            V4_SCALE_IN,
            true,
            None,
            None,
            Some(&record),
            leader_tx_to,
        )
        .await
        {
            scale_into_open_position(
                &store,
                &registry,
                &leader,
                &token_str,
                trade_id,
                position_id,
                arrival_ms,
                cfg.scale_in_max_mult,
            )
            .await;
            dedup_hold.complete();
        }
        return;
    }

    let dispatch = decide_v4_live_dispatch(
        control.mode(),
        true, // fast path authorizes live (minOut is the safety net)
        true, // verified route plan from calldata
        wallet.is_some(),
        V4_EXECUTION_UNSUPPORTED,
    );
    match dispatch {
        V4LiveDispatch::Refuse { reason } => {
            let _ = record_fast_path_trade(
                &store,
                &leader,
                &token_str,
                leader_size_weth,
                tx_hash,
                arrival_ms,
                ws_to_decision_ms,
                None,
                reason,
                false,
                None,
                None,
                Some(&record),
                leader_tx_to,
            )
            .await;
        }
        V4LiveDispatch::ProposeConfirm => {
            // Fast path skips sim — confirm mode has nothing to park safely.
            let _ = record_fast_path_trade(
                &store,
                &leader,
                &token_str,
                leader_size_weth,
                tx_hash,
                arrival_ms,
                ws_to_decision_ms,
                None,
                "v4_fast_confirm_unsupported",
                false,
                None,
                None,
                Some(&record),
                leader_tx_to,
            )
            .await;
        }
        V4LiveDispatch::EnterLive => {
            let Some((hw, nonce)) = wallet.as_ref() else {
                unreachable!("EnterLive requires a wallet");
            };
            // Design: skip clawback bytecode RPC on the fast hot path.
            cfg.copy_safety_gate = false;
            let gate_fill = execution::paper::Fill {
                // tokens=0 → execute_v4_buy minOut floors at 1 wei (wide).
                tokens: 0.0,
                weth: leader.size_weth,
                price_weth_per_token: 0.0,
                haircut_bps: 0,
                ok: true,
                tx_hash: None,
                gas_weth: None,
            };
            let is_tp_half_hold = leader.exit_mode == "tp_half_hold";
            let entry_leader = execution::EntryLeader {
                address: &leader.address,
                exit_policy: leader.exit_policy_str(),
                personal_tp_mult: is_tp_half_hold.then_some(leader.personal_tp_mult),
                personal_tp_pct: is_tp_half_hold.then_some(leader.personal_tp_pct),
                max_hold_secs: leader.max_hold_secs,
                stop_loss_enabled: leader.stop_loss_enabled,
                cluster_peer_wallet: None,
            };
            // Stamp broadcast time at the send attempt (executor still awaits
            // our inclusion inside copy_v4_live_enter — leader receipt was skipped).
            let ws_to_broadcast_ms = now_unix_ms().saturating_sub(arrival_ms);
            match execution::copy_v4_live_enter(
                &token_str,
                entry_leader,
                &record,
                &gate_fill,
                &cfg,
                &store,
                &events,
                &control,
                &registry,
                hw,
                nonce,
                arrival_ms,
            )
            .await
            {
                Ok((position_id, ws_to_tx_sent_ms)) => {
                    dedup_hold.complete();
                    let ws_to_position_ms = Some(now_unix_ms().saturating_sub(arrival_ms));
                    if let Some(trade_id) = record_fast_path_trade(
                        &store,
                        &leader,
                        &token_str,
                        leader_size_weth,
                        tx_hash,
                        arrival_ms,
                        ws_to_decision_ms,
                        Some(ws_to_broadcast_ms),
                        V4_FAST_ENTERED,
                        true,
                        Some(position_id),
                        ws_to_position_ms,
                        Some(&record),
                        leader_tx_to,
                    )
                    .await
                    {
                        if let Err(e) = store
                            .set_leader_trade_position(
                                trade_id,
                                Some(position_id),
                                ws_to_position_ms,
                                Some(ws_to_tx_sent_ms),
                            )
                            .await
                        {
                            tracing::error!(
                                leader_trade = trade_id,
                                position = position_id,
                                ?e,
                                "fast-path V4 live position opened but failed to link telemetry"
                            );
                        }
                    }
                }
                Err(err) => {
                    let (reason, halt) = classify_v4_entry_error(&err);
                    tracing::warn!(
                        leader = %leader.handle,
                        token = %token_str,
                        %tx_hash,
                        reason,
                        ?err,
                        "fast-path V4 live enter failed"
                    );
                    let _ = record_fast_path_trade(
                        &store,
                        &leader,
                        &token_str,
                        leader_size_weth,
                        tx_hash,
                        arrival_ms,
                        ws_to_decision_ms,
                        Some(ws_to_broadcast_ms),
                        reason,
                        false,
                        None,
                        None,
                        Some(&record),
                        leader_tx_to,
                    )
                    .await;
                    if halt {
                        halt_v4_entries_after_unexplained_failure(&control, &store, reason).await;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_fast_path_trade(
    store: &Store,
    leader: &crate::types::LeaderConfig,
    token_str: &str,
    leader_size_weth: f64,
    tx_hash: TxHash,
    arrival_ms: i64,
    ws_to_decision_ms: i64,
    ws_to_broadcast_ms: Option<i64>,
    reason: &str,
    actionable: bool,
    position_id: Option<i64>,
    ws_to_position_ms: Option<i64>,
    plan: Option<&crate::venues::RoutePlanRecord>,
    leader_tx_to: Option<Address>,
) -> Option<i64> {
    let new_trade = NewLeaderTrade {
        leader: leader.address.clone(),
        token: token_str.to_string(),
        side: "buy".into(),
        actionable,
        leader_price_weth: None,
        leader_size_weth: Some(leader_size_weth),
        tx_hash: Some(format!("{tx_hash:#x}")),
        gate_reason: Some(reason.to_string()),
        position_id,
        ws_arrival_ms: Some(arrival_ms),
        ws_to_receipt_ms: None,
        ws_to_classified_ms: None,
        ws_to_decision_ms: Some(ws_to_decision_ms),
        ws_to_sim_ms: Some(0),
        ws_to_position_ms,
        ws_to_broadcast_ms,
        our_size_weth: Some(leader.size_weth),
        venue: Some("v4".into()),
        resolve_source: Some("feed_calldata".into()),
        route_confidence: Some("high".into()),
        route_plan_json: plan.and_then(|r| serde_json::to_value(r).ok()),
        leader_tx_to: leader_tx_to.map(|a| format!("{a:#x}")),
        leader_tx_selector: Some(format!(
            "0x{}",
            alloy::hex::encode(super::feed_decode::SWAP_SELECTOR)
        )),
        detect_source: Some(DetectSource::Feed.as_str().to_string()),
        ..Default::default()
    };
    match store.record_leader_trade(&new_trade).await {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(
                leader = %leader.handle,
                token = %token_str,
                ?e,
                "failed to persist fast-path leader trade"
            );
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_log(
    log: &Log,
    rpc: &str,
    http: &chain::HttpProvider,
    weth: Address,
    leaders: &HashMap<Address, crate::types::LeaderConfig>,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &std::sync::Arc<ControlState>,
    registry: &ManagerRegistry,
    factories: std::sync::Arc<Vec<Address>>,
    route_cache: std::sync::Arc<crate::venues::RouteCache>,
    sim_cache: std::sync::Arc<crate::venues::SimStateCache>,
    code_cache: std::sync::Arc<crate::venues::launchpad::CodeCache>,
    family_cache: std::sync::Arc<crate::venues::launchpad::FamilyClassCache>,
    wallet: Option<&(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    dedup: &SharedDedup,
    buy_permits: &std::sync::Arc<Semaphore>,
) {
    // Captured before any RPC round-trip — the closest available proxy for
    // "the instant our WS feed told us about this" (see `latency_ms_since_block`'s
    // doc comment).
    let arrival_ms = now_unix_ms();

    let Some((_, from, to, _)) = decode_transfer(log) else {
        return;
    };
    // Whichever side matched a roster address is our leader for this log —
    // both filters are built exactly from `leaders`' keys, so at least one
    // of these lookups always hits for a log that reached us at all.
    let Some(leader_addr) = [to, from].into_iter().find(|a| leaders.contains_key(a)) else {
        return;
    };
    // Solo OFF / wrong copy_role refuse Alchemy buy enters; sells still flow
    // (kill via entries_allowed).
    if let Some(leader) = leaders.get(&to) {
        if !solo_live_enter_allowed(control) || !leader.is_solo_eligible() {
            return;
        }
    }
    let Some(tx_hash) = log.transaction_hash else {
        return;
    };
    if !lock_dedup(dedup).try_begin(tx_hash) {
        return;
    }

    let receipt = match fetch_receipt_with_retry(http, tx_hash).await {
        Ok(Some(r)) => {
            lock_dedup(dedup).complete(tx_hash);
            r
        }
        Ok(None) => {
            lock_dedup(dedup).abort(tx_hash);
            tracing::debug!(%tx_hash, "leader tx receipt not found after retries; allowing a later retry");
            return;
        }
        Err(e) => {
            lock_dedup(dedup).abort(tx_hash);
            tracing::debug!(%tx_hash, ?e, "leader tx receipt fetch failed after retries; allowing a later retry");
            return;
        }
    };
    dispatch_leader_receipt(
        rpc,
        http,
        weth,
        leaders,
        cfg,
        store,
        events,
        control,
        registry,
        factories,
        route_cache,
        sim_cache,
        code_cache,
        family_cache,
        wallet,
        buy_permits,
        receipt,
        leader_addr,
        tx_hash,
        arrival_ms,
        DetectSource::Alchemy,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_leader_receipt(
    rpc: &str,
    http: &chain::HttpProvider,
    weth: Address,
    leaders: &HashMap<Address, crate::types::LeaderConfig>,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &std::sync::Arc<ControlState>,
    registry: &ManagerRegistry,
    factories: std::sync::Arc<Vec<Address>>,
    route_cache: std::sync::Arc<crate::venues::RouteCache>,
    sim_cache: std::sync::Arc<crate::venues::SimStateCache>,
    code_cache: std::sync::Arc<crate::venues::launchpad::CodeCache>,
    family_cache: std::sync::Arc<crate::venues::launchpad::FamilyClassCache>,
    wallet: Option<&(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    buy_permits: &std::sync::Arc<Semaphore>,
    receipt: TransactionReceipt,
    leader_addr: Address,
    tx_hash: TxHash,
    arrival_ms: i64,
    detect_source: DetectSource,
) {
    let ws_to_receipt_ms = now_unix_ms().saturating_sub(arrival_ms);
    let Some(trade) =
        classify_leader_tx(http, &receipt, leader_addr, weth, parse_pool_manager(cfg)).await
    else {
        return; // transferIn/Out, LP add/remove, or some other non-swap activity — noise.
    };
    let ws_to_classified_ms = now_unix_ms().saturating_sub(arrival_ms);
    let Some(leader_cfg) = leaders.get(&leader_addr) else {
        return;
    };

    match trade.side {
        Side::Buy => {
            if !solo_live_enter_allowed(control) {
                tracing::debug!(%tx_hash, "solo buy skipped: copy_solo_enabled is off");
                return;
            }
            if !leader_cfg.is_solo_eligible() {
                tracing::debug!(
                    %tx_hash,
                    copy_role = %leader_cfg.copy_role,
                    "solo buy skipped: leader not solo-eligible"
                );
                return;
            }
            let permit = match std::sync::Arc::clone(buy_permits).try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    tracing::warn!(%tx_hash, "leader buy skipped: copytrade buy worker limit reached");
                    return;
                }
            };
            let leader = leader_cfg.clone();
            let rpc = rpc.to_owned();
            let http = http.clone();
            let cfg = cfg.clone();
            let store = store.clone();
            let events = events.clone();
            let control = std::sync::Arc::clone(control);
            let registry = registry.clone();
            let receipt_for_buy = receipt.clone();
            let wallet = wallet.cloned();
            let sim_cache = sim_cache.clone();
            let code_cache = code_cache.clone();
            let family_cache = family_cache.clone();
            let detect_source_str = detect_source.as_str();
            tokio::spawn(async move {
                let _permit = permit;
                handle_buy(
                    trade,
                    leader,
                    rpc,
                    http,
                    cfg,
                    store,
                    events,
                    control,
                    registry,
                    factories,
                    route_cache,
                    sim_cache,
                    code_cache,
                    family_cache,
                    wallet,
                    receipt_for_buy,
                    arrival_ms,
                    tx_hash,
                    receipt.block_number,
                    ws_to_receipt_ms,
                    ws_to_classified_ms,
                    detect_source_str,
                )
                .await;
            });
        }
        Side::Sell => {
            // Dispatch the mirror before the nonessential block timestamp,
            // trace, mark-price, and DB work. `handle_sell` spawns all of it.
            handle_sell(
                &trade,
                leader_cfg,
                rpc,
                http,
                store,
                registry,
                receipt.block_number,
                arrival_ms,
                tx_hash,
                leader_addr,
                &receipt,
                weth,
                factories,
                route_cache,
                cfg.copy_allow_factory_scan_fallback,
                parse_pool_manager(cfg),
            )
            .await;
        }
    }
}

/// Reentry guard as an independent, `tokio::join!`-able future — see the
/// call site in `handle_buy` for why this is split out. `Ok(None)` means "no
/// rejection" (either `prevent_reentry` is off, there's no prior position, or
/// a still-open position exists and the scale-in path handles it instead of
/// this being a reentry at all); `Ok(Some(reason))` is the gate rejection
/// reason to apply, matching the two distinct reasons the sequential version
/// logged (`reentry_blocked` vs `reentry_check_failed`).
async fn reentry_gate(
    store: &Store,
    token_str: &str,
    leader: &crate::types::LeaderConfig,
) -> Option<&'static str> {
    if !leader.prevent_reentry {
        return None;
    }
    match store
        .has_open_position_for_leader_token(token_str, &leader.address)
        .await
    {
        Ok(true) => None, // scale-in path handles this, not a reentry
        Ok(false) => match store
            .has_any_position_for_leader_token(token_str, &leader.address)
            .await
        {
            Ok(true) => Some("reentry_blocked"),
            Ok(false) => None,
            Err(e) => {
                tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "reentry check failed; refusing an unsafe copy");
                Some("reentry_check_failed")
            }
        },
        Err(e) => {
            tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "open-position check failed; refusing an unsafe copy");
            Some("reentry_check_failed")
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_buy(
    trade: DecodedTrade,
    leader: crate::types::LeaderConfig,
    rpc: String,
    http: chain::HttpProvider,
    cfg: Config,
    store: Store,
    events: broadcast::Sender<String>,
    control: std::sync::Arc<ControlState>,
    registry: ManagerRegistry,
    factories: std::sync::Arc<Vec<Address>>,
    route_cache: std::sync::Arc<crate::venues::RouteCache>,
    sim_cache: std::sync::Arc<crate::venues::SimStateCache>,
    code_cache: std::sync::Arc<crate::venues::launchpad::CodeCache>,
    family_cache: std::sync::Arc<crate::venues::launchpad::FamilyClassCache>,
    wallet: Option<(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    receipt: TransactionReceipt,
    arrival_ms: i64,
    tx_hash: TxHash,
    block_number: Option<u64>,
    ws_to_receipt_ms: i64,
    ws_to_classified_ms: i64,
    detect_source: &'static str,
) {
    let token_str = format!("{:#x}", trade.token).to_ascii_lowercase();
    let size_weth = trade.weth_amount_wei.map(wei_to_ether).unwrap_or(0.0);
    let token_amount = wei_to_ether(trade.token_amount_wei);
    let leader_price_weth = if token_amount > 0.0 {
        size_weth / token_amount
    } else {
        0.0
    };

    if size_weth <= 0.0 || size_weth < leader.min_buy_weth {
        // Below dust — not even worth a Layer B mark or a log row (pure
        // noise-floor probe clips would otherwise flood `leader_trades`).
        return;
    }

    let Ok(leader_addr) = leader.address.parse::<Address>() else {
        return;
    };
    let weth: Address = detector::WETH
        .parse()
        .expect("WETH const is a valid address");
    // Latency: `resolve_route` and `token_total_supply` are independent RPC
    // calls (the supply lookup only needs `trade.token` + the already-known
    // `leader_price_weth`, not anything `resolve_route` produces) — run them
    // concurrently instead of paying both round-trips serially. Costs one
    // extra `totalSupply` call on the Observed/NotFound/Err branches below
    // (which don't need it), a cheap trade for cutting real latency off the
    // common Executable/Actionable path, which is what `ws_to_decision_ms`
    // actually measures.
    let route_fut = super::resolve::resolve_route(
        &rpc,
        &factories,
        &store,
        &route_cache,
        &token_str,
        leader_addr,
        weth,
        &receipt,
        true, // is_buy
        cfg.copy_allow_factory_scan_fallback,
        parse_pool_manager(&cfg),
        (!cfg.gmgn_api_key.is_empty()).then_some(cfg.gmgn_api_key.as_str()),
    );
    let supply_fut = chain::token_total_supply(&rpc, trade.token);
    let (route_result, supply_result) = tokio::join!(route_fut, supply_fut);
    let mc_weth = match supply_result {
        Ok(supply) if supply > 0.0 => Some(leader_price_weth * supply),
        _ => None,
    };

    let (launch, route) = match route_result {
        Ok(super::resolve::ResolveOutcome::Executable(l, route)) => (l, route),
        Ok(super::resolve::ResolveOutcome::Observed(route)) => {
            let our_mark_price_weth =
                crate::venues::mark_price_weth(&rpc, &route, parse_pool_manager(&cfg)).await;
            tracing::info!(leader = %leader.handle, token = %token_str, venue = %route.venue, "leader bought a token on an observed venue; resolving copy eligibility");

            // observe_v4 — classify the leader's execution surface first, then
            // one cold round-trip sim authorizes (or refuses) the copy.
            // Tx to/input is fetched lazily inside observe_v4 only when the
            // unlocker is not a known-generic (common path pays zero added RPC).
            let v4 = if route.venue == crate::venues::VenueKind::V4 {
                Some(
                    observe_v4(
                        &rpc,
                        &http,
                        &cfg,
                        &control,
                        &leader,
                        &token_str,
                        &route,
                        &receipt,
                        tx_hash,
                        &code_cache,
                        &family_cache,
                        &store,
                    )
                    .await,
                )
            } else {
                None
            };

            // V2 live path — independent of V4 observe/dispatch. Enter or
            // refuse with a specific gate_reason; never fall through to
            // `{venue}_execution_unsupported`.
            if route.venue == crate::venues::VenueKind::V2 {
                handle_v2_observed(
                    &rpc,
                    &cfg,
                    &control,
                    &leader,
                    &token_str,
                    &route,
                    &store,
                    &events,
                    &registry,
                    wallet.as_ref(),
                    size_weth,
                    token_amount,
                    leader_price_weth,
                    our_mark_price_weth,
                    tx_hash,
                    arrival_ms,
                    ws_to_receipt_ms,
                    ws_to_classified_ms,
                    mc_weth,
                    detect_source,
                )
                .await;
                return;
            }

            // WS arrival → cold-sim complete. Capture immediately so plan/warm
            // work below cannot inflate it (design: not from plan start).
            let ws_to_sim_ms = v4
                .as_ref()
                .filter(|g| g.sim_duration_ms > 0)
                .map(|_| now_unix_ms().saturating_sub(arrival_ms));

            // ── Plan 1: route-plan reconstruction ──────────────────────────
            let plan_start_ms = now_unix_ms();
            let plan = crate::venues::build_route_plan(
                &rpc,
                &store,
                parse_pool_manager(&cfg),
                &receipt,
                trade.token,
            )
            .await
            .map(|p| {
                crate::venues::RoutePlanRecord::new(p, cfg.chain_id, tx_hash, receipt.block_number)
            });
            let ws_to_plan_ms = now_unix_ms().saturating_sub(plan_start_ms);

            match &plan {
                Ok(record) => tracing::info!(
                    token = %token_str,
                    hops = record.plan.hop_count(),
                    input = %record.plan.input_currency(),
                    plan_hash = %record.plan_hash,
                    hook_risks = ?record.hook_risks,
                    ws_to_plan_ms,
                    "reconstructed an executable route plan"
                ),
                Err(reason) => tracing::debug!(
                    token = %token_str, %reason, "no executable route plan for this trade"
                ),
            }

            // ── Plan 2: warm-state simulation ──────────────────────────────
            // When a verified plan is available AND the route is V4, run
            // `simulate_route_plan` to produce the same buy/sell/haircut
            // telemetry that `observe_v4` produces — but via the warm
            // prefetched path (one sim, not two cold ones). Shadow-only:
            // populates `plan_sim_*` columns but does NOT gate or size.
            let mut plan_sim_fields = PlanSimFields::default();
            if let (Ok(record), true) = (&plan, route.venue == crate::venues::VenueKind::V4) {
                if let Some(pool_manager) = parse_pool_manager(&cfg) {
                    let sim_start_ms = now_unix_ms();
                    let amount_in_wei = super::weth_to_wei(leader.size_weth);
                    let swapper_owner = wallet
                        .as_ref()
                        .map(|(w, _)| w.address)
                        .unwrap_or(Address::ZERO);
                    let sim_cfg = crate::venues::PlanSimCfg {
                        pool_manager,
                        weth_address: weth,
                        swapper_owner,
                        require_sell_check: true,
                        prefetch_timeout_ms: 200,
                        fund_native_wei: amount_in_wei * 2,
                    };
                    match crate::venues::simulate_route_plan(
                        &record.plan,
                        alloy::primitives::U256::from(amount_in_wei),
                        &rpc,
                        &sim_cfg,
                        &sim_cache,
                    )
                    .await
                    {
                        Ok(result) => {
                            let plan_to_sim_ms = now_unix_ms().saturating_sub(sim_start_ms);
                            tracing::info!(
                                token = %token_str,
                                buy_ok = result.buy_ok,
                                sell_ok = result.sell_ok,
                                haircut_bps = result.haircut_bps,
                                prefetch_us = result.prefetch_duration_us,
                                evm_us = result.evm_duration_us,
                                sim_block = result.sim_block,
                                "plan sim completed (shadow telemetry)"
                            );
                            plan_sim_fields = PlanSimFields {
                                ws_to_plan_ms: Some(ws_to_plan_ms),
                                plan_to_sim_ms: Some(plan_to_sim_ms),
                                prefetch_duration_us: Some(result.prefetch_duration_us as i32),
                                evm_duration_us: Some(result.evm_duration_us as i32),
                                plan_sim_buy_ok: Some(result.buy_ok),
                                plan_sim_sell_ok: Some(result.sell_ok),
                                plan_sim_tokens_out: Some(result.tokens_out.to_string()),
                                plan_sim_haircut_bps: shadow::haircut_bps_for_db(
                                    result.haircut_bps,
                                ),
                                plan_sim_block: Some(result.sim_block as i64),
                                plan_sim_duration_us: Some(
                                    (result.prefetch_duration_us + result.evm_duration_us) as i32,
                                ),
                                plan_sim_reason: (!result.buy_ok)
                                    .then(|| "plan_sim_buy_failed".to_string())
                                    .or_else(|| {
                                        (!result.sell_ok)
                                            .then(|| "plan_sim_sell_failed".to_string())
                                    }),
                            };
                        }
                        Err(e) => {
                            let plan_to_sim_ms = now_unix_ms().saturating_sub(sim_start_ms);
                            tracing::warn!(token = %token_str, ?e, "plan sim failed (shadow)");
                            plan_sim_fields = PlanSimFields {
                                ws_to_plan_ms: Some(ws_to_plan_ms),
                                plan_to_sim_ms: Some(plan_to_sim_ms),
                                plan_sim_reason: Some(format!("{e:#}")),
                                ..Default::default()
                            };
                        }
                    }
                }
            }

            // Use warm sim result for telemetry when available, fall back to
            // observe_v4's cold sim result otherwise.
            let our_revm_price_weth = plan_sim_fields
                .our_revm_price_weth(&leader)
                .or_else(|| v4.as_ref().and_then(|o| o.our_revm_price_weth()));
            let v4_haircut_bps = plan_sim_fields
                .plan_sim_haircut_bps
                .or_else(|| v4.as_ref().and_then(|o| o.haircut_bps()));

            let gate_reason_static = match &v4 {
                Some(o) => o.reason,
                None => {
                    // Non-V4 observed venues still have no live adapter.
                    record_unresolved_buy(
                        &store,
                        &leader,
                        &token_str,
                        leader_price_weth,
                        size_weth,
                        token_amount,
                        tx_hash,
                        arrival_ms,
                        ws_to_receipt_ms,
                        ws_to_classified_ms,
                        &format!("{}_execution_unsupported", route.venue),
                        Some(&route),
                        our_mark_price_weth,
                        our_revm_price_weth,
                        v4_haircut_bps,
                        Some(plan),
                        plan_sim_fields,
                        ws_to_sim_ms,
                        None,
                        None,
                        detect_source,
                    )
                    .await;
                    return;
                }
            };
            let observed_surface = v4.as_ref().and_then(|g| g.surface.as_ref());

            let dispatch = decide_v4_live_dispatch(
                control.mode(),
                v4.as_ref().is_some_and(|g| g.authorizes_live()),
                plan.is_ok(),
                wallet.is_some(),
                gate_reason_static,
            );
            let ws_to_decision_ms = Some(now_unix_ms().saturating_sub(arrival_ms));

            // Surface upsert is telemetry — never await it on the path to a
            // live send (same fire-and-forget convention as buy enrichment).
            if let Some(gate) = v4.as_ref() {
                spawn_launchpad_surface_upsert(
                    gate,
                    &store,
                    &events,
                    &code_cache,
                    &rpc,
                    cfg.chain_id,
                    tx_hash,
                    size_weth,
                );
            }

            // Scale-in (branch-review Important #1): a second Observed V4 buy
            // while we already hold (leader, token) must ConfirmAdd via the
            // shared manager — not call copy_v4_live_enter (DuplicateOpenPosition).
            let open_ids = store
                .open_position_ids_for_leader_token(&token_str, &leader.address)
                .await
                .unwrap_or_default();
            if let Some(position_id) = v4_observed_scale_in_target(dispatch, &open_ids) {
                let Ok(record) = plan else {
                    unreachable!("scale-in dispatch requires a verified route plan");
                };
                if let Some(trade_id) = record_v4_leader_trade(
                    &store,
                    &leader,
                    &token_str,
                    leader_price_weth,
                    size_weth,
                    token_amount,
                    tx_hash,
                    arrival_ms,
                    ws_to_receipt_ms,
                    ws_to_classified_ms,
                    V4_SCALE_IN,
                    &route,
                    our_mark_price_weth,
                    our_revm_price_weth,
                    v4_haircut_bps,
                    Some(&record),
                    &plan_sim_fields,
                    ws_to_sim_ms,
                    ws_to_decision_ms,
                    true,
                    None,
                    None,
                    observed_surface,
                    detect_source,
                )
                .await
                {
                    scale_into_open_position(
                        &store,
                        &registry,
                        &leader,
                        &token_str,
                        trade_id,
                        position_id,
                        arrival_ms,
                        cfg.scale_in_max_mult,
                    )
                    .await;
                }
                return;
            }

            match dispatch {
                V4LiveDispatch::Refuse { reason } => {
                    record_unresolved_buy(
                        &store,
                        &leader,
                        &token_str,
                        leader_price_weth,
                        size_weth,
                        token_amount,
                        tx_hash,
                        arrival_ms,
                        ws_to_receipt_ms,
                        ws_to_classified_ms,
                        reason,
                        Some(&route),
                        our_mark_price_weth,
                        our_revm_price_weth,
                        v4_haircut_bps,
                        Some(plan),
                        plan_sim_fields,
                        ws_to_sim_ms,
                        ws_to_decision_ms,
                        observed_surface,
                        detect_source,
                    )
                    .await;
                }
                V4LiveDispatch::ProposeConfirm => {
                    let Ok(record) = plan else {
                        unreachable!("ProposeConfirm requires a verified route plan");
                    };
                    let pool_address = route
                        .pool_id
                        .clone()
                        .unwrap_or_else(|| format!("v4:{}", record.plan_hash));
                    let weth_is_token0 = route
                        .pool_key
                        .as_ref()
                        .map(|k| k.currency0 == "0x0000000000000000000000000000000000000000")
                        .unwrap_or(true);
                    match execution::propose_copy_entry(
                        &token_str,
                        &pool_address,
                        weth_is_token0,
                        &leader.address,
                        &store,
                        &events,
                        mc_weth,
                        leader.size_weth,
                    )
                    .await
                    {
                        Ok(pending_id) => {
                            let trade_id = record_v4_leader_trade(
                                &store,
                                &leader,
                                &token_str,
                                leader_price_weth,
                                size_weth,
                                token_amount,
                                tx_hash,
                                arrival_ms,
                                ws_to_receipt_ms,
                                ws_to_classified_ms,
                                "v4_confirm_pending",
                                &route,
                                our_mark_price_weth,
                                our_revm_price_weth,
                                v4_haircut_bps,
                                Some(&record),
                                &plan_sim_fields,
                                ws_to_sim_ms,
                                ws_to_decision_ms,
                                true,
                                None,
                                None,
                                observed_surface,
                                detect_source,
                            )
                            .await;
                            if let Some(trade_id) = trade_id {
                                if let Err(e) =
                                    store.set_leader_trade_pending(trade_id, pending_id).await
                                {
                                    tracing::error!(
                                        leader_trade = trade_id,
                                        pending_id,
                                        ?e,
                                        "proposed V4 copytrade entry but failed to link durable telemetry"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(leader = %leader.handle, token = %token_str, %e, "V4 confirm propose failed");
                            record_unresolved_buy(
                                &store,
                                &leader,
                                &token_str,
                                leader_price_weth,
                                size_weth,
                                token_amount,
                                tx_hash,
                                arrival_ms,
                                ws_to_receipt_ms,
                                ws_to_classified_ms,
                                "v4_confirm_propose_failed",
                                Some(&route),
                                our_mark_price_weth,
                                our_revm_price_weth,
                                v4_haircut_bps,
                                Some(Ok(record)),
                                plan_sim_fields,
                                ws_to_sim_ms,
                                ws_to_decision_ms,
                                observed_surface,
                                detect_source,
                            )
                            .await;
                        }
                    }
                }
                V4LiveDispatch::EnterLive => {
                    let Ok(record) = plan else {
                        unreachable!("EnterLive requires a verified route plan");
                    };
                    let Some(fill) = v4.as_ref().and_then(|g| g.fill.clone()) else {
                        unreachable!("EnterLive requires an authorizing gate fill");
                    };
                    let Some((hw, nonce)) = wallet.as_ref() else {
                        unreachable!("EnterLive requires a wallet");
                    };
                    let is_tp_half_hold = leader.exit_mode == "tp_half_hold";
                    let entry_leader = execution::EntryLeader {
                        address: &leader.address,
                        exit_policy: leader.exit_policy_str(),
                        personal_tp_mult: is_tp_half_hold.then_some(leader.personal_tp_mult),
                        personal_tp_pct: is_tp_half_hold.then_some(leader.personal_tp_pct),
                        max_hold_secs: leader.max_hold_secs,
                        stop_loss_enabled: leader.stop_loss_enabled,
                        cluster_peer_wallet: None,
                    };
                    match execution::copy_v4_live_enter(
                        &token_str,
                        entry_leader,
                        &record,
                        &fill,
                        &cfg,
                        &store,
                        &events,
                        &control,
                        &registry,
                        hw,
                        nonce,
                        arrival_ms,
                    )
                    .await
                    {
                        Ok((position_id, ws_to_tx_sent_ms)) => {
                            let ws_to_position_ms = Some(now_unix_ms().saturating_sub(arrival_ms));
                            if let Some(trade_id) = record_v4_leader_trade(
                                &store,
                                &leader,
                                &token_str,
                                leader_price_weth,
                                size_weth,
                                token_amount,
                                tx_hash,
                                arrival_ms,
                                ws_to_receipt_ms,
                                ws_to_classified_ms,
                                V4_LIVE_ENTERED,
                                &route,
                                our_mark_price_weth,
                                our_revm_price_weth,
                                v4_haircut_bps,
                                Some(&record),
                                &plan_sim_fields,
                                ws_to_sim_ms,
                                ws_to_decision_ms,
                                true,
                                Some(position_id),
                                ws_to_position_ms,
                                observed_surface,
                                detect_source,
                            )
                            .await
                            {
                                if let Err(e) = store
                                    .set_leader_trade_position(
                                        trade_id,
                                        Some(position_id),
                                        ws_to_position_ms,
                                        Some(ws_to_tx_sent_ms),
                                    )
                                    .await
                                {
                                    tracing::error!(
                                        leader_trade = trade_id,
                                        position = position_id,
                                        ?e,
                                        "opened V4 live position but failed to link durable telemetry"
                                    );
                                }
                            }
                        }
                        Err(execution::PaperEnterError::DuplicateOpenPosition) => {
                            // Lost the race between open-ids lookup and
                            // open_v4_copytrade_position — retry once as scale-in.
                            match store
                                .open_position_ids_for_leader_token(&token_str, &leader.address)
                                .await
                            {
                                Ok(ids) if !ids.is_empty() => {
                                    if let Some(trade_id) = record_v4_leader_trade(
                                        &store,
                                        &leader,
                                        &token_str,
                                        leader_price_weth,
                                        size_weth,
                                        token_amount,
                                        tx_hash,
                                        arrival_ms,
                                        ws_to_receipt_ms,
                                        ws_to_classified_ms,
                                        V4_SCALE_IN,
                                        &route,
                                        our_mark_price_weth,
                                        our_revm_price_weth,
                                        v4_haircut_bps,
                                        Some(&record),
                                        &plan_sim_fields,
                                        ws_to_sim_ms,
                                        ws_to_decision_ms,
                                        true,
                                        None,
                                        None,
                                        observed_surface,
                                        detect_source,
                                    )
                                    .await
                                    {
                                        scale_into_open_position(
                                            &store,
                                            &registry,
                                            &leader,
                                            &token_str,
                                            trade_id,
                                            ids[0],
                                            arrival_ms,
                                            cfg.scale_in_max_mult,
                                        )
                                        .await;
                                    }
                                }
                                _ => {
                                    record_unresolved_buy(
                                        &store,
                                        &leader,
                                        &token_str,
                                        leader_price_weth,
                                        size_weth,
                                        token_amount,
                                        tx_hash,
                                        arrival_ms,
                                        ws_to_receipt_ms,
                                        ws_to_classified_ms,
                                        "duplicate_open_position",
                                        Some(&route),
                                        our_mark_price_weth,
                                        our_revm_price_weth,
                                        v4_haircut_bps,
                                        Some(Ok(record)),
                                        plan_sim_fields,
                                        ws_to_sim_ms,
                                        ws_to_decision_ms,
                                        observed_surface,
                                        detect_source,
                                    )
                                    .await;
                                }
                            }
                        }
                        Err(e) => {
                            let (reason, halt) = classify_v4_entry_error(&e);
                            tracing::warn!(
                                leader = %leader.handle,
                                token = %token_str,
                                %e,
                                reason,
                                halt,
                                "V4 live entry failed; no paper fallback"
                            );
                            if halt {
                                halt_v4_entries_after_unexplained_failure(&control, &store, reason)
                                    .await;
                            }
                            if reason == "v4_insufficient_float" {
                                if let Some(w) = wallet.clone() {
                                    execution::rebalance::trigger(
                                        cfg.clone(),
                                        w,
                                        std::sync::Arc::clone(&control),
                                        execution::rebalance::RebalanceState::global(),
                                    );
                                }
                            }
                            record_unresolved_buy(
                                &store,
                                &leader,
                                &token_str,
                                leader_price_weth,
                                size_weth,
                                token_amount,
                                tx_hash,
                                arrival_ms,
                                ws_to_receipt_ms,
                                ws_to_classified_ms,
                                reason,
                                Some(&route),
                                our_mark_price_weth,
                                our_revm_price_weth,
                                v4_haircut_bps,
                                Some(Ok(record)),
                                plan_sim_fields,
                                ws_to_sim_ms,
                                ws_to_decision_ms,
                                observed_surface,
                                detect_source,
                            )
                            .await;
                        }
                    }
                }
            }
            return;
        }
        Ok(super::resolve::ResolveOutcome::NotFound) => {
            // 2026-07-24 finding: this used to `return` here with only a
            // debug log — a leader buy we correctly classified would vanish
            // with zero trace (no dashboard row, no alert) whenever the
            // token's pool wasn't on our one hardcoded V3 factory (e.g. a
            // Uniswap V4 PoolManager route, or a factory we don't query).
            // Record it anyway so it's visible and alertable even though we
            // can't simulate a fill or copy it.
            tracing::info!(leader = %leader.handle, token = %token_str, "leader bought a token with no resolvable route; recording as unresolved, not copying");
            record_unresolved_buy(
                &store,
                &leader,
                &token_str,
                leader_price_weth,
                size_weth,
                token_amount,
                tx_hash,
                arrival_ms,
                ws_to_receipt_ms,
                ws_to_classified_ms,
                "unresolved_pool",
                None,
                None,
                None,
                None,
                None,
                PlanSimFields::default(),
                None,
                None,
                None,
                detect_source,
            )
            .await;
            return;
        }
        Err(e) => {
            tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "resolve_route failed; recording as unresolved, not copying");
            record_unresolved_buy(
                &store,
                &leader,
                &token_str,
                leader_price_weth,
                size_weth,
                token_amount,
                tx_hash,
                arrival_ms,
                ws_to_receipt_ms,
                ws_to_classified_ms,
                "resolve_route_failed",
                None,
                None,
                None,
                None,
                None,
                PlanSimFields::default(),
                None,
                None,
                None,
                detect_source,
            )
            .await;
            return;
        }
    };

    let Ok(pool) = launch.pool_address.parse::<Address>() else {
        return;
    };
    let classification = filters::classify_buy(&leader, size_weth, mc_weth);

    let mut new_trade = NewLeaderTrade {
        leader: leader.address.clone(),
        token: token_str.clone(),
        side: "buy".into(),
        actionable: matches!(classification, Classification::Actionable),
        leader_price_weth: Some(leader_price_weth),
        leader_mc_weth: mc_weth,
        leader_size_weth: Some(size_weth),
        tx_hash: Some(format!("{tx_hash:#x}")),
        ws_arrival_ms: Some(arrival_ms),
        ws_to_receipt_ms: Some(ws_to_receipt_ms),
        ws_to_classified_ms: Some(ws_to_classified_ms),
        our_size_weth: Some(leader.size_weth),
        venue: Some(route.venue.as_str().to_string()),
        resolve_source: Some(route.resolve_source.as_str().to_string()),
        route_confidence: Some(route.confidence.as_str().to_string()),
        route_json: serde_json::to_value(&route).ok(),
        leader_token_amount: Some(token_amount),
        detect_source: Some(detect_source.to_string()),
        ..Default::default()
    };

    if classification != Classification::Actionable {
        let trade_id = match store.record_leader_trade(&new_trade).await {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "failed to persist non-actionable leader trade");
                return;
            }
        };
        spawn_buy_enrichment(
            trade_id,
            rpc,
            http,
            store,
            pool,
            launch.weth_is_token0,
            leader_price_weth,
            block_number,
            arrival_ms,
        );
        return;
    }

    // Warm routes (cache/registry) skip blocking revm — contract minOut is the
    // hard guard. Cold first sightings (receipt/factory) keep today's gate.
    let warm_route = matches!(
        route.resolve_source,
        crate::venues::ResolveSource::Cache | crate::venues::ResolveSource::Registry
    );
    let simulated_fill = if warm_route {
        let rpc_bg = rpc.clone();
        let pool_bg = launch.pool_address.clone();
        let token_bg = token_str.clone();
        let weth_is_token0 = launch.weth_is_token0;
        let size_wei = super::weth_to_wei(leader.size_weth);
        let arrival_bg = arrival_ms;
        tokio::spawn(async move {
            let Ok(pool) = pool_bg.parse::<Address>() else {
                return;
            };
            let Ok(token) = token_bg.parse::<Address>() else {
                return;
            };
            let Ok(weth) = detector::WETH.parse::<Address>() else {
                return;
            };
            let sim_start = now_unix_ms();
            match paper::simulate_paper_buy(&rpc_bg, pool, token, weth, weth_is_token0, size_wei)
                .await
            {
                Ok(fill) => tracing::debug!(
                    token = %token_bg,
                    haircut_bps = fill.haircut_bps,
                    ws_to_sim_ms = now_unix_ms().saturating_sub(arrival_bg),
                    sim_ms = now_unix_ms().saturating_sub(sim_start),
                    "warm-route background sim (telemetry only)"
                ),
                Err(e) => tracing::debug!(token = %token_bg, ?e, "warm-route background sim failed"),
            }
        });
        // Optimistic fill for paper sizing / copy_enter; live uses mark+minOut.
        let tokens = if leader_price_weth > 0.0 {
            leader.size_weth / leader_price_weth
        } else {
            0.0
        };
        Some(paper::Fill {
            tokens,
            weth: leader.size_weth,
            price_weth_per_token: leader_price_weth,
            haircut_bps: 0,
            ok: true,
            tx_hash: None,
            gas_weth: None,
        })
    } else {
        match (
            launch.pool_address.parse::<Address>(),
            token_str.parse::<Address>(),
            detector::WETH.parse::<Address>(),
        ) {
            (Ok(pool), Ok(token), Ok(weth)) => paper::simulate_paper_buy(
                &rpc,
                pool,
                token,
                weth,
                launch.weth_is_token0,
                super::weth_to_wei(leader.size_weth),
            )
            .await
            .ok(),
            _ => None,
        }
    };
    if warm_route {
        // Leave revm/haircut unset so gate_simulated_fill cannot veto on a
        // synthetic optimistic fill; contract minOut remains the hard guard.
        new_trade.ws_to_sim_ms = Some(0);
    } else {
        new_trade.our_revm_price_weth = simulated_fill
            .as_ref()
            .map(|fill| fill.price_weth_per_token);
        new_trade.haircut_bps = simulated_fill
            .as_ref()
            .and_then(|fill| shadow::haircut_bps_for_db(fill.haircut_bps));
        new_trade.ws_to_sim_ms = Some(now_unix_ms().saturating_sub(arrival_ms));
    }

    let mut decision = filters::gate_simulated_fill(
        &leader,
        leader_price_weth,
        new_trade.our_revm_price_weth,
        new_trade.haircut_bps,
    );
    // A2 (2026-07-26 copytrade-paper-to-live plan): the kill switch must
    // reach copytrade entries. Checked here, before the leader-liveness
    // re-check below, so a kill blocks BOTH a brand-new entry and a
    // scale-in add — `copy_enter`'s own re-check (right at the point of
    // persisting/spawning) covers the gap between this check and that call,
    // the same "check-then-act race" `ManagerCommand::ConfirmAdd` already
    // guards against for scanner scale-ins.
    if decision == filters::CopyGateDecision::Enter && !control.entries_allowed() {
        decision = filters::CopyGateDecision::Reject("killed");
    }
    // Latency: the three checks below (exposure, leader-config re-check,
    // reentry) are each pure DB reads that don't depend on each other's
    // *outcome* — the old code ran them one after another, paying three
    // sequential DB round-trips even though nothing stops them firing at
    // once. Fired concurrently via `tokio::join!`, then applied in the same
    // priority order as before (exposure > leader-config > reentry) so
    // behavior/precedence is unchanged — only the wall-clock cost of getting
    // there is lower. Only runs at all if the (free, in-memory) kill-switch
    // check above didn't already reject, same as before.
    //
    // A3 (2026-07-26 copytrade-paper-to-live plan): the global exposure caps
    // must apply to copytrade, same as scanner. `check_exposure` is pure and
    // venue-agnostic — the same function `pipeline::run`'s auto-entry branch
    // calls, just fed a copytrade size.
    //
    // Scale-in aware (2026-07-27): a repeat buy into a position we already
    // hold goes through `check_scale_in_exposure` instead, which drops the
    // concurrency and per-token caps — see that function's doc comment for
    // why the per-token cap was the wrong bound for adds, and
    // `scale_into_open_position` for the `scale_in_max_mult` ceiling that
    // replaces it. Whether this buy IS a scale-in needs the open-position
    // lookup, so that query moves up into the join below (it was already
    // being run further down, just sequentially — this is one fewer
    // round-trip on the entry path, not one more).
    //
    // Reentry guard (2026-07-24 request): blocks opening a brand-new position
    // for a token we've already fully cycled through with this leader
    // (closed, not currently open). Deliberately does NOT block scale-in
    // into a position that's still open — see the scale-in branch below —
    // since "don't re-enter a token we're done with" and "add to a token
    // we're actively riding" are different intents.
    let mut open_ids: Vec<i64> = Vec::new();
    if decision == filters::CopyGateDecision::Enter {
        let exposure_fut = execution::exposure_snapshot_for(&store, &token_str);
        let leaders_fut = store.list_leaders();
        let reentry_fut = reentry_gate(&store, &token_str, &leader);
        let open_ids_fut = store.open_position_ids_for_leader_token(&token_str, &leader.address);
        let ((_, snapshot), leaders_result, reentry_reason, open_ids_result) =
            tokio::join!(exposure_fut, leaders_fut, reentry_fut, open_ids_fut);
        open_ids = open_ids_result.unwrap_or_default();

        let limits = ExposureLimits::from_control(&control, &cfg);
        let exposure = if open_ids.is_empty() {
            exposure_entry::check_exposure(leader.size_weth, &snapshot, &limits)
        } else {
            exposure_entry::check_scale_in_exposure(leader.size_weth, &snapshot, &limits)
        };
        match exposure {
            exposure_entry::EntryDecision::Enter => {}
            exposure_entry::EntryDecision::Skip(reason) => {
                decision = filters::CopyGateDecision::Reject(reason);
            }
        }
        if decision == filters::CopyGateDecision::Enter {
            match leaders_result.ok().and_then(|leaders| {
                leaders
                    .into_iter()
                    .find(|current| current.address == leader.address)
            }) {
                Some(current) if current.is_solo_eligible() && current == leader => {}
                Some(current) if !current.is_solo_eligible() => {
                    decision = filters::CopyGateDecision::Reject("leader_disabled")
                }
                Some(_) => decision = filters::CopyGateDecision::Reject("leader_config_changed"),
                None => decision = filters::CopyGateDecision::Reject("leader_removed"),
            }
        }
        if decision == filters::CopyGateDecision::Enter {
            if let Some(reason) = reentry_reason {
                decision = filters::CopyGateDecision::Reject(reason);
            }
        }
    }
    new_trade.ws_to_decision_ms = Some(now_unix_ms().saturating_sub(arrival_ms));
    if let filters::CopyGateDecision::Reject(reason) = &decision {
        new_trade.actionable = false;
        new_trade.gate_reason = Some((*reason).to_string());
        tracing::info!(leader = %leader.handle, token = %token_str, reason, "copytrade buy rejected");
    }
    // Rejected rows still await the insert (no send to race). Enter path
    // spawns the insert so broadcast is not blocked on DB — missing a
    // pre-send trade row is acceptable; missing a position after fill is not.
    if !matches!(decision, filters::CopyGateDecision::Enter) {
        let trade_id = match store.record_leader_trade(&new_trade).await {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "failed to persist leader trade");
                return;
            }
        };
        spawn_buy_enrichment(
            trade_id,
            rpc,
            http,
            store,
            pool,
            launch.weth_is_token0,
            leader_price_weth,
            block_number,
            arrival_ms,
        );
        return;
    }

    let store_bg = store.clone();
    let trade_bg = new_trade.clone();
    let leader_handle = leader.handle.clone();
    let token_bg = token_str.clone();
    let trade_id_handle = tokio::spawn(async move {
        match store_bg.record_leader_trade(&trade_bg).await {
            Ok(id) => Some(id),
            Err(e) => {
                tracing::warn!(leader = %leader_handle, token = %token_bg, ?e, "failed to persist leader trade (spawned)");
                None
            }
        }
    });

    let Some(fill) = simulated_fill else {
        unreachable!("gate permits only a valid simulated fill");
    };
    // Scale-in (2026-07-24 request): a leader's 2nd/3rd+ buy of a
    // token we already hold *from them* folds into the existing
    // position via the same ConfirmAdd path the scanner's
    // confirmation-add uses, instead of being dropped as a
    // DuplicateOpenPosition. One position identity, one exit policy,
    // mirrors the leader DCA-ing into a bag they already hold.
    //
    // `open_ids` was resolved up in the exposure-gate join (it decides
    // which exposure check applies), so there's nothing to re-query
    // here — and no TOCTOU regression: the authoritative claim is
    // still `open_copytrade_position`'s atomic insert, whose
    // `DuplicateOpenPosition` error is handled below.
    if let Some(&position_id) = open_ids.first() {
        let trade_id = trade_id_handle.await.ok().flatten();
        if let Some(trade_id) = trade_id {
            scale_into_open_position(
                &store,
                &registry,
                &leader,
                &token_str,
                trade_id,
                position_id,
                arrival_ms,
                cfg.scale_in_max_mult,
            )
            .await;
            spawn_buy_enrichment(
                trade_id,
                rpc,
                http,
                store,
                pool,
                launch.weth_is_token0,
                leader_price_weth,
                block_number,
                arrival_ms,
            );
        }
        return;
    }

    let enter_outcome = super::copy_enter(
        &token_str,
        &launch.pool_address,
        launch.weth_is_token0,
        &leader,
        &cfg,
        &store,
        &events,
        &control,
        &registry,
        wallet.as_ref(),
        mc_weth,
        fill,
        arrival_ms,
    )
    .await;
    let trade_id = trade_id_handle.await.ok().flatten();
    let Some(trade_id) = trade_id else {
        if let Err(e) = &enter_outcome {
            tracing::warn!(leader = %leader.handle, token = %token_str, %e, "copy_enter finished but leader_trade row missing");
        }
        return;
    };

    match enter_outcome {
        Ok(super::CopyEntryOutcome::Opened {
            position_id,
            ws_to_tx_sent_ms,
        }) => {
            if let Err(e) = store
                .set_leader_trade_position(
                    trade_id,
                    Some(position_id),
                    Some(now_unix_ms().saturating_sub(arrival_ms)),
                    ws_to_tx_sent_ms,
                )
                .await
            {
                tracing::error!(
                    leader_trade = trade_id,
                    position = position_id,
                    ?e,
                    "opened copytrade position but failed to link durable telemetry"
                );
            }
        }
        Ok(super::CopyEntryOutcome::Proposed { pending_id }) => {
            if let Err(e) = store.set_leader_trade_pending(trade_id, pending_id).await {
                tracing::error!(
                    leader_trade = trade_id,
                    pending_id,
                    ?e,
                    "proposed copytrade entry but failed to link durable telemetry"
                );
            }
        }
        Err(execution::PaperEnterError::DuplicateOpenPosition) => {
            match store
                .open_position_ids_for_leader_token(&token_str, &leader.address)
                .await
            {
                Ok(ids) if !ids.is_empty() => {
                    scale_into_open_position(
                        &store,
                        &registry,
                        &leader,
                        &token_str,
                        trade_id,
                        ids[0],
                        arrival_ms,
                        cfg.scale_in_max_mult,
                    )
                    .await;
                }
                _ => {
                    if let Err(e) = store
                        .mark_leader_trade_rejected(trade_id, "duplicate_open_position")
                        .await
                    {
                        tracing::warn!(
                            leader_trade = trade_id,
                            ?e,
                            "failed to relabel rejected leader trade"
                        );
                    }
                }
            }
        }
        Err(e @ execution::PaperEnterError::Killed) => {
            tracing::info!(leader = %leader.handle, token = %token_str, "copy_enter skipped: kill switch engaged between gate and entry");
            if let Err(e) = store.mark_leader_trade_rejected(trade_id, "killed").await {
                tracing::warn!(
                    leader_trade = trade_id,
                    ?e,
                    "failed to relabel rejected leader trade"
                );
            }
            let _ = e;
        }
        Err(e @ execution::PaperEnterError::LiveNotSupported(_)) => {
            tracing::error!(leader = %leader.handle, token = %token_str, %e, "control.mode() is 'auto' but no live wallet is configured; refusing rather than silently paper-trading");
            if let Err(e) = store
                .mark_leader_trade_rejected(trade_id, "live_not_supported")
                .await
            {
                tracing::warn!(
                    leader_trade = trade_id,
                    ?e,
                    "failed to relabel rejected leader trade"
                );
            }
        }
        Err(e @ execution::PaperEnterError::ClawbackSuspected(_)) => {
            tracing::error!(leader = %leader.handle, token = %token_str, %e, "LIVE copytrade buy refused by A5 bytecode clawback check");
            if let Err(e) = store
                .mark_leader_trade_rejected(trade_id, "clawback_suspected")
                .await
            {
                tracing::warn!(
                    leader_trade = trade_id,
                    ?e,
                    "failed to relabel rejected leader trade"
                );
            }
        }
        Err(e) => {
            tracing::warn!(leader = %leader.handle, token = %token_str, %e, "copy_enter failed");
            if let Err(e) = store
                .mark_leader_trade_rejected(trade_id, "copy_enter_failed")
                .await
            {
                tracing::warn!(
                    leader_trade = trade_id,
                    ?e,
                    "failed to relabel rejected leader trade"
                );
            }
        }
    }
    spawn_buy_enrichment(
        trade_id,
        rpc,
        http,
        store,
        pool,
        launch.weth_is_token0,
        leader_price_weth,
        block_number,
        arrival_ms,
    );
}

/// B4 (2026-07-26 plan): would adding `leader.size_weth` more fresh capital
/// push this position's `fresh_capital_weth` past `leader.size_weth *
/// scale_in_max_mult`? Pure — no RPC, no store — so the cap arithmetic is
/// unit-testable without a database. Deliberately checks FRESH capital only
/// (see `Position::fresh_capital_weth`'s doc comment) — a position that has
/// grown from gains or a TP1-continuation add is not affected by this cap,
/// only by how much NEW capital leader-follow buys have put at risk.
fn fresh_capital_cap_reached(
    current_fresh_capital_weth: f64,
    leader_size_weth: f64,
    scale_in_max_mult: f64,
) -> bool {
    let cap = leader_size_weth * scale_in_max_mult;
    current_fresh_capital_weth + leader_size_weth > cap
}

/// Fold another `leader.size_weth` clip into a position we already hold for
/// this (leader, token) pair, via the same `ManagerCommand::ConfirmAdd` path
/// the scanner's confirmation-add uses (see `pipeline.rs`). Bounded wait so a
/// wedged manager can't hang the buy handler forever; any non-success outcome
/// just relabels the trade rather than retrying further — the leader's next
/// buy (if any) gets its own shot at scaling in.
///
/// B4 (2026-07-26 plan): checks the fresh-capital cap FIRST, before ever
/// touching the manager — a leader's Nth conviction buy still shows up on the
/// dashboard (via the `fresh_capital_cap_reached` `gate_reason`) instead of
/// silently vanishing, but never adds NEW capital past the cap. The position
/// itself is never touched/exited by this — it keeps riding on whatever size
/// it already has, and can still grow further through gains or a TP1 add.
#[allow(clippy::too_many_arguments)]
async fn scale_into_open_position(
    store: &Store,
    registry: &ManagerRegistry,
    leader: &crate::types::LeaderConfig,
    token_str: &str,
    trade_id: i64,
    position_id: i64,
    arrival_ms: i64,
    scale_in_max_mult: f64,
) {
    match store.get_position(position_id).await {
        Ok(Some(pos))
            if fresh_capital_cap_reached(
                pos.fresh_capital_weth,
                leader.size_weth,
                scale_in_max_mult,
            ) =>
        {
            tracing::info!(leader = %leader.handle, token = %token_str, position = position_id, fresh_capital_weth = pos.fresh_capital_weth, leader_size_weth = leader.size_weth, scale_in_max_mult, "scale-in skipped: fresh-capital cap reached (position keeps riding at its current size)");
            if let Err(e) = store
                .mark_leader_trade_rejected(trade_id, "fresh_capital_cap_reached")
                .await
            {
                tracing::warn!(
                    leader_trade = trade_id,
                    ?e,
                    "failed to relabel rejected leader trade"
                );
            }
            return;
        }
        Ok(_) => {} // under the cap, or position vanished — let the ConfirmAdd send below discover the latter itself
        Err(e) => {
            tracing::warn!(leader = %leader.handle, token = %token_str, position = position_id, ?e, "failed to read position for fresh-capital check; refusing an unbounded scale-in");
            if let Err(e) = store
                .mark_leader_trade_rejected(trade_id, "scale_in_cap_check_failed")
                .await
            {
                tracing::warn!(
                    leader_trade = trade_id,
                    ?e,
                    "failed to relabel rejected leader trade"
                );
            }
            return;
        }
    }

    let weth_in_wei = super::weth_to_wei(leader.size_weth);
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<bool>();
    let sent = registry.try_send(
        position_id,
        execution::ManagerCommand::ConfirmAdd {
            weth_in_wei,
            reply: reply_tx,
        },
    );
    if !sent {
        tracing::info!(leader = %leader.handle, token = %token_str, position = position_id, "scale-in dropped: position manager not registered (already closing?)");
        if let Err(e) = store
            .mark_leader_trade_rejected(trade_id, "scale_in_no_manager")
            .await
        {
            tracing::warn!(
                leader_trade = trade_id,
                ?e,
                "failed to relabel rejected leader trade"
            );
        }
        return;
    }
    match tokio::time::timeout(Duration::from_secs(15), reply_rx).await {
        Ok(Ok(true)) => {
            tracing::info!(leader = %leader.handle, token = %token_str, position = position_id, "leader repeat-buy scaled into open position");
            if let Err(e) = store
                .set_leader_trade_position(
                    trade_id,
                    Some(position_id),
                    Some(now_unix_ms().saturating_sub(arrival_ms)),
                    // Scale-ins land through the manager's `ConfirmAdd`/`do_buy`
                    // path (fill-source dispatch off the position row's own
                    // mode), not `copy_live_enter` — no per-call send timing
                    // is available here to record.
                    None,
                )
                .await
            {
                tracing::error!(
                    leader_trade = trade_id,
                    position = position_id,
                    ?e,
                    "scaled in but failed to link durable telemetry"
                );
            }
        }
        Ok(Ok(false)) => {
            tracing::info!(leader = %leader.handle, token = %token_str, position = position_id, "scale-in attempt failed (sim/store error or position already closed)");
            if let Err(e) = store
                .mark_leader_trade_rejected(trade_id, "scale_in_failed")
                .await
            {
                tracing::warn!(
                    leader_trade = trade_id,
                    ?e,
                    "failed to relabel rejected leader trade"
                );
            }
        }
        Ok(Err(_)) | Err(_) => {
            tracing::warn!(leader = %leader.handle, token = %token_str, position = position_id, "scale-in reply channel dropped or timed out");
            if let Err(e) = store
                .mark_leader_trade_rejected(trade_id, "scale_in_timeout")
                .await
            {
                tracing::warn!(
                    leader_trade = trade_id,
                    ?e,
                    "failed to relabel rejected leader trade"
                );
            }
        }
    }
}

/// Best-effort Layer A sim for a V4 `Observed` route (2026-07-26 plan Phase
/// 2). `(None, None)` for anything outside this sim's scope (the
/// admin-dashboard-toggleable `control.copy_allow_v4` off, no resolved
/// `PoolKey`, WETH-quoted rather than native, or the sim itself
/// erroring/failing) — callers must treat that identically to "not
/// measured", never as a bad price. Sizes the sim off `leader.size_weth`
/// (what we'd actually copy at, same convention `handle_buy`'s V3 path
/// uses), NOT the leader's own observed clip size.
/// What the watcher does with an authorizing V4 cold-sim + verified plan.
/// Pure of I/O so the mode matrix is unit-testable without a wallet/DB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum V4LiveDispatch {
    /// Named refusal — never opens paper, never sends.
    Refuse { reason: &'static str },
    /// `ExecMode::Auto` + wallet: call [`execution::copy_v4_live_enter`].
    EnterLive,
    /// `ExecMode::Confirm` + verified plan: park for operator approval.
    ProposeConfirm,
}

/// Decide live/confirm/paper handling for an Observed V4 buy.
///
/// Authorization still requires the cold sim (`authorizes_live`) **and** a
/// verified `RoutePlanRecord`. Paper mode never opens a production paper
/// position (`production_paper_disabled`). Auto without a wallet refuses
/// rather than falling back to paper.
fn decide_v4_live_dispatch(
    mode: ExecMode,
    authorizes_live: bool,
    has_verified_route_plan: bool,
    has_wallet: bool,
    gate_reason: &'static str,
) -> V4LiveDispatch {
    if !authorizes_live {
        return V4LiveDispatch::Refuse {
            reason: gate_reason,
        };
    }
    if !has_verified_route_plan {
        return V4LiveDispatch::Refuse {
            reason: V4_ROUTE_PLAN_REQUIRED,
        };
    }
    match mode {
        ExecMode::Paper => V4LiveDispatch::Refuse {
            reason: PRODUCTION_PAPER_DISABLED,
        },
        ExecMode::Confirm => V4LiveDispatch::ProposeConfirm,
        ExecMode::Auto => {
            if has_wallet {
                V4LiveDispatch::EnterLive
            } else {
                V4LiveDispatch::Refuse {
                    reason: V4_LIVE_WALLET_MISSING,
                }
            }
        }
    }
}

/// When EnterLive / ProposeConfirm would run but `(leader, token)` already
/// has an open position, fold the buy into that position via ConfirmAdd.
/// Refuse never scales in. Pure — unit-tested without a wallet/DB.
fn v4_observed_scale_in_target(dispatch: V4LiveDispatch, open_ids: &[i64]) -> Option<i64> {
    match dispatch {
        V4LiveDispatch::EnterLive | V4LiveDispatch::ProposeConfirm => open_ids.first().copied(),
        V4LiveDispatch::Refuse { .. } => None,
    }
}

/// Map a live-entry error to a durable `gate_reason` and whether new V4
/// entries should halt (`copy_allow_v4=false`). Explained refusals (kill,
/// float, clawback, duplicate) do not halt; unexplained send/receipt/persist
/// failures do. Shared by auto EnterLive and confirm-approve live paths.
pub(crate) fn classify_v4_entry_error(err: &PaperEnterError) -> (&'static str, bool) {
    match err {
        PaperEnterError::Store(_) => (V4_POSITION_PERSIST_FAILED, true),
        PaperEnterError::NotSellable => (V4_RECEIPT_FAILED, true),
        PaperEnterError::Killed => ("killed", false),
        PaperEnterError::DuplicateOpenPosition => ("duplicate_open_position", false),
        PaperEnterError::LiveNotSupported(_) => (V4_LIVE_WALLET_MISSING, false),
        PaperEnterError::ClawbackSuspected(_) => ("clawback_suspected", false),
        PaperEnterError::UnknownLaunch | PaperEnterError::BadAddress => {
            ("v4_entry_bad_address", false)
        }
        PaperEnterError::LiquidityDried(_) => ("liquidity_dried", false),
        PaperEnterError::SimFailed(msg) => {
            let lower = msg.to_ascii_lowercase();
            // Already-halted / operator-disabled — do not re-halt.
            if lower.contains("v4_disabled") {
                return (V4_DISABLED, false);
            }
            // Nonce cache was behind the chain and could not be reconciled.
            // Nothing was broadcast, so there is no unexplained on-chain state —
            // the criterion for halting — and the next entry starts from a
            // resynced counter. Refuse this one, stay enabled.
            if execution::executor::looks_like_stale_nonce_refusal(&lower) {
                return (NONCE_STALE_REFUSED, false);
            }
            if lower.contains("v4_insufficient_native_float")
                || lower.contains("insufficient_native_float")
            {
                return ("v4_insufficient_float", false);
            }
            if lower.contains("credited zero")
                || lower.contains("reverted")
                || lower.contains("receipt")
            {
                return (V4_RECEIPT_FAILED, true);
            }
            if lower.contains("route plan")
                || lower.contains("bytecode")
                || lower.contains("swapper_v4")
            {
                return ("v4_entry_validation_failed", false);
            }
            (V4_SEND_FAILED, true)
        }
    }
}

/// Disable new V4 entries via durable `copy_allow_v4=false` without engaging
/// the global kill switch (exits must stay up). Reuses
/// [`execution::manager::disable_new_v4_entries`].
pub(crate) async fn halt_v4_entries_after_unexplained_failure(
    control: &ControlState,
    store: &Store,
    reason: &str,
) {
    crate::execution::manager::disable_new_v4_entries(control, store, reason).await;
}

/// Single cold round-trip simulation result that both refuses/authorizes a
/// V4 copy and carries the fill later tasks reuse without re-simulating.
/// Keeps the *reason we can't copy it* separate from the *fill we proved*,
/// which is the distinction the previous `(Option<f64>, Option<i32>)` return
/// type could not express: `(None, None)` collapsed "the toggle is off",
/// "we never resolved the PoolKey", "this pool isn't native-quoted" and "the
/// sim errored" into one indistinguishable value, and every one of them was
/// then recorded as the same generic `v4_execution_unsupported`.
#[derive(Debug, Clone)]
struct V4GateResult {
    /// The `gate_reason` to record — the most specific capital blocker found.
    reason: &'static str,
    /// Pre-`fee_reject` reason for launchpad learning / persistence / alerts.
    /// Capital decisions still honor `reason` (which may be the fee ceiling).
    learning_reason: &'static str,
    /// Proven buy fill from the cold round-trip sim, when it cleared.
    fill: Option<crate::execution::paper::Fill>,
    /// Wall-clock ms spent inside `simulate_v4_round_trip` (0 if never called).
    sim_duration_ms: i64,
    /// Leader execution surface classified before the sim (None on early refuse).
    surface: Option<crate::venues::launchpad::ExecutionSurface>,
    /// Family key when fingerprinting ran (`None` on the free generic path).
    family_hash: Option<B256>,
    /// Surface class decided before / alongside the sim.
    class: Option<crate::venues::launchpad::SurfaceClass>,
}

impl V4GateResult {
    fn authorizes_live(&self) -> bool {
        self.reason == V4_EXECUTION_UNSUPPORTED && self.fill.as_ref().is_some_and(|f| f.ok)
    }

    fn our_revm_price_weth(&self) -> Option<f64> {
        self.fill.as_ref().map(|f| f.price_weth_per_token)
    }

    fn haircut_bps(&self) -> Option<i32> {
        if let Some(fill) = &self.fill {
            return shadow::haircut_bps_for_db(fill.haircut_bps);
        }
        // Unsellable is already named by `reason` / `gate_reason` — do not
        // write i32::MAX into the integer column (prod had 340 such rows in
        // 7 days poisoning every haircut average).
        None
    }
}

/// `gate_reason` values this produces, most-specific-first. `v4_execution_
/// unsupported` now means every static check + cold sim cleared — the watcher
/// then either enters live (`v4_live_entered`), proposes confirm, or records a
/// mode/plan refusal. Counting that bucket alone measures the real V4
/// opportunity; before this split it absorbed all seven of the others.
const V4_DISABLED: &str = "v4_disabled";
const V4_MULTI_HOP: &str = "v4_multi_hop";
const V4_POOL_KEY_UNRESOLVED: &str = "v4_pool_key_unresolved";
const V4_POOL_MANAGER_UNCONFIGURED: &str = "v4_pool_manager_unconfigured";
const V4_QUOTE_CURRENCY_UNSUPPORTED: &str = "v4_quote_currency_unsupported";
const V4_SIM_ERROR: &str = "v4_sim_error";
const V4_SIM_UNSELLABLE: &str = "v4_sim_unsellable";
const V4_EXECUTION_UNSUPPORTED: &str = "v4_execution_unsupported";
const V4_LIVE_ENTERED: &str = "v4_live_entered";
const V4_SCALE_IN: &str = "v4_scale_in";
const V4_ROUTE_PLAN_REQUIRED: &str = "v4_route_plan_required";
const PRODUCTION_PAPER_DISABLED: &str = "production_paper_disabled";
const V4_LIVE_WALLET_MISSING: &str = "live_not_supported";
/// Venue-independent refusal: the hot wallet's nonce counter was behind the
/// chain (an out-of-band send from the same key, most often) and could not be
/// reconciled within the retry budget. Nothing was broadcast, so the entry is
/// simply skipped and the venue stays enabled.
const NONCE_STALE_REFUSED: &str = "nonce_stale_refused";

const V4_SEND_FAILED: &str = "v4_send_failed";
const V4_RECEIPT_FAILED: &str = "v4_receipt_failed";
const V4_POSITION_PERSIST_FAILED: &str = "v4_position_persist_failed";

/// Launchpad-gated reasons, split out of the old `v4_sim_unsellable` blob
/// (design §6). `v4_sim_unsellable` now means only what it says: the buy
/// worked and the round trip did not. Detection-only: no adapter execution.
const LAUNCHPAD_EXTERNAL_BUYS_DISABLED: &str = "launchpad_external_buys_disabled";
const LAUNCHPAD_HOOK_REJECTED: &str = "launchpad_hook_rejected";
/// Confirmed gated family with no inventory tag.
const LAUNCHPAD_ADAPTER_MISSING: &str = "launchpad_adapter_missing";
/// Confirmed gated family with an inventory tag — still not executable;
/// Phase 1 proved the buy entrypoint is not adapter-callable.
const LAUNCHPAD_GATED_NOT_CALLABLE: &str = "launchpad_gated_not_callable";

/// Convert a successful cold `V4SimOutput` into the paper `Fill` later tasks
/// reuse — one conversion per authorization, no second sim.
///
/// Returns `None` unless the shared actionable rule clears (same floor as
/// `simulate_paper_buy` / `simulate_paper_buy_v4`), so dust and honeypot
/// haircuts are refused here rather than authorizing live/paper open.
fn v4_fill_from_sim(amount_in_wei: u128, sim: &crate::venues::V4SimOutput) -> Option<paper::Fill> {
    let tokens = sim.tokens_out.to_string().parse::<f64>().ok()? / 1e18;
    if !paper::buy_fill_is_actionable(sim.buy_ok, sim.sell_ok, sim.haircut_bps, tokens) {
        return None;
    }
    let weth = amount_in_wei as f64 / 1e18;
    Some(paper::Fill {
        tokens,
        weth,
        price_weth_per_token: weth / tokens,
        haircut_bps: sim.haircut_bps,
        ok: true,
        tx_hash: None,
        gas_weth: None,
    })
}

/// Map a failed cold round trip to the most specific reason available. This is
/// the split of the old blob: only a *buy*-step gate-shaped revert is a
/// launchpad reason, only a sell-step failure is `v4_sim_unsellable`, and our
/// own harness failing is `v4_sim_error`.
fn v4_gate_reason_for_failure(
    failure: &crate::venues::sim::V4SimFailure,
    hook: Address,
) -> &'static str {
    use crate::venues::launchpad::revert::{classify_revert, GateShape};
    use crate::venues::sim::V4SimStep;

    match failure.step {
        V4SimStep::SwapperDeploy | V4SimStep::FloatFund => V4_SIM_ERROR,
        V4SimStep::Buy => match classify_revert(failure, hook) {
            GateShape::ExternalBuysDisabled => LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            GateShape::HookRejected => LAUNCHPAD_HOOK_REJECTED,
            GateShape::NotGateShaped => V4_SIM_UNSELLABLE,
        },
        V4SimStep::Sell => V4_SIM_UNSELLABLE,
    }
}

/// True when the leader unlocked the pool through our own swapper — free
/// signal that this buy is not launchpad-shaped (no RPC / DB).
fn is_known_generic_unlocker(cfg: &Config, unlocker: Address) -> bool {
    for raw in [&cfg.swapper_v4_address, &cfg.swapper_address] {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.parse::<Address>().ok() == Some(unlocker) {
            return true;
        }
    }
    false
}


const V2_DISABLED: &str = "v2_disabled";
const V2_POOL_UNRESOLVED: &str = "v2_pool_unresolved";
const V2_ORIENTATION_UNRESOLVED: &str = "v2_orientation_unresolved";
const V2_SIM_ERROR: &str = "v2_sim_error";
const V2_SIM_UNSELLABLE: &str = "v2_sim_unsellable";
const V2_LIVE_ENTERED: &str = "v2_live_entered";
const V2_SEND_FAILED: &str = "v2_send_failed";
const V2_LIVE_WALLET_MISSING: &str = "live_not_supported";
const V2_SCALE_IN: &str = "v2_scale_in";
const V2_CONFIRM_PENDING: &str = "v2_confirm_pending";
const V2_RECEIPT_FAILED: &str = "v2_receipt_failed";
const V2_POSITION_PERSIST_FAILED: &str = "v2_position_persist_failed";

/// Map a live V2 entry error to a durable `gate_reason` and whether new V2
/// entries should halt (`copy_allow_v2=false`). V2 twin of
/// [`classify_v4_entry_error`]: explained refusals (kill switch, float
/// shortfall, duplicate, operator-disabled) do not halt, because the system
/// already understands why they happened. Unexplained send / receipt / persist
/// failures do halt — those mean we may have spent WETH without a position
/// record to manage it, and repeating that blindly is how capital disappears.
pub(crate) fn classify_v2_entry_error(err: &PaperEnterError) -> (&'static str, bool) {
    match err {
        PaperEnterError::Store(_) => (V2_POSITION_PERSIST_FAILED, true),
        PaperEnterError::NotSellable => (V2_RECEIPT_FAILED, true),
        PaperEnterError::Killed => ("killed", false),
        PaperEnterError::DuplicateOpenPosition => ("duplicate_open_position", false),
        PaperEnterError::LiveNotSupported(_) => (V2_LIVE_WALLET_MISSING, false),
        PaperEnterError::ClawbackSuspected(_) => ("clawback_suspected", false),
        PaperEnterError::UnknownLaunch | PaperEnterError::BadAddress => {
            ("v2_entry_bad_address", false)
        }
        PaperEnterError::LiquidityDried(_) => ("liquidity_dried", false),
        PaperEnterError::SimFailed(msg) => {
            let lower = msg.to_ascii_lowercase();
            // Already-halted / operator-disabled — do not re-halt.
            if lower.contains("v2_disabled") {
                return (V2_DISABLED, false);
            }
            // Nothing broadcast — see `classify_v4_entry_error`.
            if execution::executor::looks_like_stale_nonce_refusal(&lower) {
                return (NONCE_STALE_REFUSED, false);
            }
            if lower.contains("v2_insufficient_weth_float")
                || lower.contains("insufficient_weth_float")
            {
                return ("v2_insufficient_float", false);
            }
            if lower.contains("credited zero")
                || lower.contains("reverted")
                || lower.contains("receipt")
            {
                return (V2_RECEIPT_FAILED, true);
            }
            if lower.contains("weth_is_token0")
                || lower.contains("bytecode")
                || lower.contains("swapper_v2")
            {
                return ("v2_entry_validation_failed", false);
            }
            (V2_SEND_FAILED, true)
        }
    }
}

/// Disable new V2 entries via durable `copy_allow_v2=false` without engaging
/// the global kill switch (exits must stay up).
pub(crate) async fn halt_v2_entries_after_unexplained_failure(
    control: &ControlState,
    store: &Store,
    reason: &str,
) {
    crate::execution::manager::disable_new_v2_entries(control, store, reason).await;
}

struct V2GateResult {
    reason: &'static str,
    fill: Option<paper::Fill>,
    sim_duration_ms: i64,
    pool: Option<Address>,
    weth_is_token0: Option<bool>,
    fee_bps: u64,
}

fn v2_fill_from_sim(amount_in_wei: u128, sim: &crate::venues::V2SimOutput) -> Option<paper::Fill> {
    let tokens = sim.tokens_out.to_string().parse::<f64>().ok()? / 1e18;
    if !paper::buy_fill_is_actionable(sim.buy_ok, sim.sell_ok, sim.haircut_bps, tokens) {
        return None;
    }
    let weth = amount_in_wei as f64 / 1e18;
    Some(paper::Fill {
        tokens,
        weth,
        price_weth_per_token: weth / tokens,
        haircut_bps: sim.haircut_bps,
        ok: true,
        tx_hash: None,
        gas_weth: None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn observe_v2(
    rpc: &str,
    _cfg: &Config,
    control: &ControlState,
    leader: &crate::types::LeaderConfig,
    token_str: &str,
    route: &crate::venues::RouteDescriptor,
) -> V2GateResult {
    let refused = |reason| V2GateResult {
        reason,
        fill: None,
        sim_duration_ms: 0,
        pool: None,
        weth_is_token0: None,
        fee_bps: crate::execution::route::DEFAULT_V2_FEE_BPS,
    };

    if !control.copy_allow_v2() {
        return refused(V2_DISABLED);
    }
    let Some(pool_str) = route.pool_address.as_ref() else {
        return refused(V2_POOL_UNRESOLVED);
    };
    let Ok(pool) = pool_str.parse::<Address>() else {
        return refused(V2_POOL_UNRESOLVED);
    };
    let Ok(token) = token_str.parse::<Address>() else {
        return refused(V2_POOL_UNRESOLVED);
    };
    let Ok(weth) = crate::detector::WETH.parse::<Address>() else {
        return refused(V2_POOL_UNRESOLVED);
    };

    let weth_is_token0 = match route.weth_is_token0 {
        Some(v) => v,
        None => match resolve_v2_weth_is_token0(rpc, pool, weth).await {
            Some(v) => v,
            None => return refused(V2_ORIENTATION_UNRESOLVED),
        }
    };

    let fee_bps = route
        .fee_tier
        .map(|f| f as u64)
        .unwrap_or(crate::execution::route::DEFAULT_V2_FEE_BPS);
    let amount_in_wei = super::weth_to_wei(leader.size_weth);
    let sim_start = now_unix_ms();
    let sim = match crate::venues::simulate_v2_round_trip(crate::venues::V2SimParams {
        rpc_url: rpc.to_string(),
        pool,
        token,
        weth,
        weth_is_token0,
        fee_bps,
        weth_in_wei: amount_in_wei,
    })
    .await
    {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(token = %token_str, ?e, "v2 cold sim errored");
            return refused(V2_SIM_ERROR);
        }
    };
    let sim_duration_ms = now_unix_ms().saturating_sub(sim_start);

    let Some(fill) = v2_fill_from_sim(amount_in_wei, &sim) else {
        tracing::info!(
            token = %token_str,
            buy_ok = sim.buy_ok,
            sell_ok = sim.sell_ok,
            haircut_bps = sim.haircut_bps,
            "v2 cold sim refused (unsellable/dust)"
        );
        return V2GateResult {
            reason: V2_SIM_UNSELLABLE,
            fill: None,
            sim_duration_ms,
            pool: Some(pool),
            weth_is_token0: Some(weth_is_token0),
            fee_bps,
        };
    };

    V2GateResult {
        reason: "v2_execution_ready",
        fill: Some(fill),
        sim_duration_ms,
        pool: Some(pool),
        weth_is_token0: Some(weth_is_token0),
        fee_bps,
    }
}

/// Portfolio-level entry gate for the V2 live path: global exposure caps,
/// leader-config re-check, and the reentry guard.
///
/// `handle_buy` runs these three concurrently for the V3 Executable path, but
/// its Observed branch returns before reaching that block, so the V2 path has
/// to run them itself — otherwise V2 entries ignore the `ExposureLimits` caps
/// and the reentry cooldown that every other capital path respects. The kill
/// switch and duplicate-open check are already enforced inside
/// [`execution::copy_v2_live_enter`], so they are not repeated here.
///
/// Returns the rejection reason to record, or `None` to proceed.
async fn v2_portfolio_gate(
    store: &Store,
    cfg: &Config,
    control: &ControlState,
    leader: &crate::types::LeaderConfig,
    token_str: &str,
    open_ids: &[i64],
) -> Option<&'static str> {
    let exposure_fut = execution::exposure_snapshot_for(store, token_str);
    let leaders_fut = store.list_leaders();
    let reentry_fut = reentry_gate(store, token_str, leader);
    let ((_, snapshot), leaders_result, reentry_reason) =
        tokio::join!(exposure_fut, leaders_fut, reentry_fut);

    let limits = ExposureLimits::from_control(control, cfg);
    // A repeat buy into a position we still hold drops the concurrency and
    // per-token caps — `scale_into_open_position`'s `scale_in_max_mult` is the
    // ceiling for adds instead. Same split `handle_buy` makes.
    let exposure = if open_ids.is_empty() {
        exposure_entry::check_exposure(leader.size_weth, &snapshot, &limits)
    } else {
        exposure_entry::check_scale_in_exposure(leader.size_weth, &snapshot, &limits)
    };
    let current = leaders_result
        .ok()
        .and_then(|leaders| leaders.into_iter().find(|c| c.address == leader.address));
    apply_portfolio_gate(exposure, current.as_ref(), leader, reentry_reason)
}

/// Precedence for the three portfolio checks: exposure > leader-config >
/// reentry, matching `handle_buy`'s ordering. Pure so the precedence itself is
/// unit-testable without a DB.
fn apply_portfolio_gate(
    exposure: exposure_entry::EntryDecision,
    current: Option<&crate::types::LeaderConfig>,
    observed: &crate::types::LeaderConfig,
    reentry_reason: Option<&'static str>,
) -> Option<&'static str> {
    if let exposure_entry::EntryDecision::Skip(reason) = exposure {
        return Some(reason);
    }
    match current {
        Some(c) if c.is_solo_eligible() && c == observed => {}
        Some(c) if !c.is_solo_eligible() => return Some("leader_disabled"),
        Some(_) => return Some("leader_config_changed"),
        None => return Some("leader_removed"),
    }
    reentry_reason
}

async fn resolve_v2_weth_is_token0(rpc: &str, pool: Address, weth: Address) -> Option<bool> {
    let provider = chain::http_provider(rpc).ok()?;
    let pair = IUniswapV2PairOrient::new(pool, &provider);
    let t0 = pair.token0().call().await.ok()?._0;
    Some(t0 == weth)
}

#[allow(clippy::too_many_arguments)]
async fn handle_v2_observed(
    rpc: &str,
    cfg: &Config,
    control: &std::sync::Arc<ControlState>,
    leader: &crate::types::LeaderConfig,
    token_str: &str,
    route: &crate::venues::RouteDescriptor,
    store: &Store,
    events: &broadcast::Sender<String>,
    registry: &ManagerRegistry,
    wallet: Option<&(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    size_weth: f64,
    token_amount: f64,
    leader_price_weth: f64,
    our_mark_price_weth: Option<f64>,
    tx_hash: TxHash,
    arrival_ms: i64,
    ws_to_receipt_ms: i64,
    ws_to_classified_ms: i64,
    mc_weth: Option<f64>,
    detect_source: &'static str,
) {
    let gate = observe_v2(rpc, cfg, control, leader, token_str, route).await;
    let ws_to_sim_ms = if gate.sim_duration_ms > 0 {
        Some(now_unix_ms().saturating_sub(arrival_ms))
    } else {
        None
    };
    let our_revm_price_weth = gate.fill.as_ref().map(|f| f.price_weth_per_token);
    let haircut = gate
        .fill
        .as_ref()
        .map(|f| f.haircut_bps.min(i64::MAX as u64) as i32);

    let open_ids = store
        .open_position_ids_for_leader_token(token_str, &leader.address)
        .await
        .unwrap_or_default();

    // Exposure caps / leader-config / reentry, before either the scale-in or
    // the fresh-entry branch below can commit capital. Skipped in Paper mode,
    // which refuses with `PRODUCTION_PAPER_DISABLED` regardless and would only
    // pay the DB round-trips to reach the same answer.
    if gate.fill.is_some() && control.mode() != ExecMode::Paper {
        if let Some(reason) =
            v2_portfolio_gate(store, cfg, control, leader, token_str, &open_ids).await
        {
            tracing::info!(leader = %leader.handle, token = %token_str, reason, "v2 copy rejected by portfolio gate");
            record_unresolved_buy(
                store,
                leader,
                token_str,
                leader_price_weth,
                size_weth,
                token_amount,
                tx_hash,
                arrival_ms,
                ws_to_receipt_ms,
                ws_to_classified_ms,
                reason,
                Some(route),
                our_mark_price_weth,
                our_revm_price_weth,
                haircut,
                None,
                PlanSimFields::default(),
                ws_to_sim_ms,
                Some(now_unix_ms().saturating_sub(arrival_ms)),
                None,
                detect_source,
            )
            .await;
            return;
        }
    }

    if gate.fill.is_some() && !open_ids.is_empty() {
        let position_id = open_ids[0];
        record_unresolved_buy(
            store,
            leader,
            token_str,
            leader_price_weth,
            size_weth,
            token_amount,
            tx_hash,
            arrival_ms,
            ws_to_receipt_ms,
            ws_to_classified_ms,
            V2_SCALE_IN,
            Some(route),
            our_mark_price_weth,
            our_revm_price_weth,
            haircut,
            None,
            PlanSimFields::default(),
            ws_to_sim_ms,
            Some(now_unix_ms().saturating_sub(arrival_ms)),
            None,
            detect_source,
        )
        .await;
        // Best-effort scale-in: trade_id is not returned by record_unresolved_buy,
        // so pass 0 and let scale_into_open_position no-op link if needed.
        scale_into_open_position(
            store,
            registry,
            leader,
            token_str,
            0,
            position_id,
            arrival_ms,
            cfg.scale_in_max_mult,
        )
        .await;
        return;
    }

    if gate.fill.is_none() {
        record_unresolved_buy(
            store,
            leader,
            token_str,
            leader_price_weth,
            size_weth,
            token_amount,
            tx_hash,
            arrival_ms,
            ws_to_receipt_ms,
            ws_to_classified_ms,
            gate.reason,
            Some(route),
            our_mark_price_weth,
            our_revm_price_weth,
            haircut,
            None,
            PlanSimFields::default(),
            ws_to_sim_ms,
            Some(now_unix_ms().saturating_sub(arrival_ms)),
            None,
            detect_source,
        )
        .await;
        return;
    }

    let fill = gate.fill.as_ref().expect("checked");
    let pool = gate.pool.expect("fill implies pool");
    let weth_is_token0 = gate.weth_is_token0.expect("fill implies orientation");

    match control.mode() {
        ExecMode::Paper => {
            record_unresolved_buy(
                store,
                leader,
                token_str,
                leader_price_weth,
                size_weth,
                token_amount,
                tx_hash,
                arrival_ms,
                ws_to_receipt_ms,
                ws_to_classified_ms,
                PRODUCTION_PAPER_DISABLED,
                Some(route),
                our_mark_price_weth,
                our_revm_price_weth,
                haircut,
                None,
                PlanSimFields::default(),
                ws_to_sim_ms,
                Some(now_unix_ms().saturating_sub(arrival_ms)),
                None,
                detect_source,
            )
            .await;
        }
        ExecMode::Confirm => {
            // Persist the V2 route so approve_entry can distinguish V2 from V3
            // (pending_entries has no venue column — venue_registry is the link).
            let mut route_for_reg = route.clone();
            route_for_reg.weth_is_token0 = Some(weth_is_token0);
            if gate.fee_bps != crate::execution::route::DEFAULT_V2_FEE_BPS {
                route_for_reg.fee_tier = Some(gate.fee_bps as u32);
            }
            if let Err(e) = store.upsert_venue_registry(token_str, &route_for_reg).await {
                tracing::warn!(?e, "failed to upsert v2 venue_registry before confirm propose");
            }
            let reason = match execution::propose_copy_entry(
                token_str,
                &format!("{pool:#x}"),
                weth_is_token0,
                &leader.address,
                store,
                events,
                mc_weth,
                leader.size_weth,
            )
            .await
            {
                Ok(_) => V2_CONFIRM_PENDING,
                Err(e) => {
                    tracing::warn!(?e, "v2 confirm propose failed");
                    V2_SEND_FAILED
                }
            };
            record_unresolved_buy(
                store,
                leader,
                token_str,
                leader_price_weth,
                size_weth,
                token_amount,
                tx_hash,
                arrival_ms,
                ws_to_receipt_ms,
                ws_to_classified_ms,
                reason,
                Some(route),
                our_mark_price_weth,
                our_revm_price_weth,
                haircut,
                None,
                PlanSimFields::default(),
                ws_to_sim_ms,
                Some(now_unix_ms().saturating_sub(arrival_ms)),
                None,
                detect_source,
            )
            .await;
        }
        ExecMode::Auto => {
            let Some((hw, nonce)) = wallet else {
                record_unresolved_buy(
                    store,
                    leader,
                    token_str,
                    leader_price_weth,
                    size_weth,
                    token_amount,
                    tx_hash,
                    arrival_ms,
                    ws_to_receipt_ms,
                    ws_to_classified_ms,
                    V2_LIVE_WALLET_MISSING,
                    Some(route),
                    our_mark_price_weth,
                    our_revm_price_weth,
                    haircut,
                    None,
                    PlanSimFields::default(),
                    ws_to_sim_ms,
                    Some(now_unix_ms().saturating_sub(arrival_ms)),
                    None,
                    detect_source,
                )
                .await;
                return;
            };
            let is_tp_half_hold = leader.exit_mode == "tp_half_hold";
            let entry_leader = execution::EntryLeader {
                address: &leader.address,
                exit_policy: leader.exit_policy_str(),
                personal_tp_mult: is_tp_half_hold.then_some(leader.personal_tp_mult),
                personal_tp_pct: is_tp_half_hold.then_some(leader.personal_tp_pct),
                max_hold_secs: leader.max_hold_secs,
                stop_loss_enabled: leader.stop_loss_enabled,
                cluster_peer_wallet: None,
            };
            let reason = match execution::copy_v2_live_enter(
                token_str,
                &format!("{pool:#x}"),
                weth_is_token0,
                gate.fee_bps,
                entry_leader,
                fill,
                cfg,
                store,
                events,
                control,
                registry,
                hw,
                nonce,
                arrival_ms,
            )
            .await
            {
                Ok(_) => V2_LIVE_ENTERED,
                Err(e) => {
                    let (reason, should_halt) = classify_v2_entry_error(&e);
                    tracing::warn!(token = %token_str, ?e, reason, should_halt, "v2 live enter failed");
                    if should_halt {
                        halt_v2_entries_after_unexplained_failure(
                            control,
                            store,
                            &format!("{reason} token={token_str}"),
                        )
                        .await;
                    }
                    if reason == "v2_insufficient_float" {
                        execution::rebalance::trigger(
                            cfg.clone(),
                            (hw.clone(), nonce.clone()),
                            std::sync::Arc::clone(control),
                            execution::rebalance::RebalanceState::global(),
                        );
                    }
                    reason
                }
            };
            record_unresolved_buy(
                store,
                leader,
                token_str,
                leader_price_weth,
                size_weth,
                token_amount,
                tx_hash,
                arrival_ms,
                ws_to_receipt_ms,
                ws_to_classified_ms,
                reason,
                Some(route),
                our_mark_price_weth,
                our_revm_price_weth,
                haircut,
                None,
                PlanSimFields::default(),
                ws_to_sim_ms,
                Some(now_unix_ms().saturating_sub(arrival_ms)),
                None,
                detect_source,
            )
            .await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn observe_v4(
    rpc: &str,
    provider: &chain::HttpProvider,
    cfg: &Config,
    control: &ControlState,
    leader: &crate::types::LeaderConfig,
    token_str: &str,
    route: &crate::venues::RouteDescriptor,
    receipt: &TransactionReceipt,
    tx_hash: TxHash,
    code_cache: &crate::venues::launchpad::CodeCache,
    family_cache: &crate::venues::launchpad::FamilyClassCache,
    store: &Store,
) -> V4GateResult {
    use crate::venues::launchpad::{classify_surface, GateState, SurfaceClass};

    let refused = |reason| V4GateResult {
        reason,
        learning_reason: reason,
        fill: None,
        sim_duration_ms: 0,
        surface: None,
        family_hash: None,
        class: None,
    };

    if !control.copy_allow_v4() {
        return refused(V4_DISABLED);
    }
    // Multi-hop is checked before the `PoolKey`, because a route with several
    // hops is out of scope regardless of whether we pinned down which pool
    // holds the token (2026-07-26 plan §10) — and reporting it as merely
    // "unresolved" would imply it's one indexer warm-up away from being
    // copyable, which the funnel in that plan is sized against.
    if route.is_v4_multi_hop() {
        return refused(V4_MULTI_HOP);
    }
    let Some(key) = route.pool_key.clone() else {
        return refused(V4_POOL_KEY_UNRESOLVED);
    };
    let Some(pool_manager) = parse_pool_manager(cfg) else {
        return refused(V4_POOL_MANAGER_UNCONFIGURED);
    };

    // A static fee above the ceiling is a hard reject, but it does not stop
    // the sim below from producing useful telemetry, so it is applied as a
    // reason override at the end rather than as an early return.
    let fee_reject = crate::venues::pool_key::fee_ceiling_reason(
        key.fee,
        crate::venues::pool_key::DEFAULT_FEE_CEILING,
    );

    const NATIVE: &str = "0x0000000000000000000000000000000000000000";
    if key.currency0 != NATIVE && key.currency1 != NATIVE {
        // WETH-quoted (or otherwise non-native) — out of scope for the first
        // live cut per the parent plan's C3, and `venues::sim` refuses it
        // outright rather than guessing, so there is no telemetry to collect.
        return refused(fee_reject.unwrap_or(V4_QUOTE_CURRENCY_UNSUPPORTED));
    }

    // ---- Surface-first classification (design §5.3 as amended by A1) ----
    let hook: Address = key.hooks.parse().unwrap_or(Address::ZERO);

    // Unlocker is free from receipt logs — resolve it before any tx RPC so
    // the ~99% known-generic path pays zero added eth_getTransactionByHash.
    let unlocker = crate::venues::launchpad::v4_swap_senders(receipt, pool_manager)
        .into_iter()
        .next();
    let unlocker_is_known_generic = unlocker.is_some_and(|u| is_known_generic_unlocker(cfg, u));

    let (tx_to, calldata) = if unlocker_is_known_generic {
        (None, Bytes::new())
    } else {
        match fetch_tx_to_and_input(provider, tx_hash).await {
            Ok((to, input, _)) => (to, input),
            Err(e) => {
                tracing::debug!(%tx_hash, ?e, "tx to/input fetch failed for surface classify");
                (None, Bytes::new())
            }
        }
    };

    let surface = crate::venues::launchpad::surface::surface_from_receipt(
        cfg.chain_id,
        receipt,
        tx_to,
        &calldata,
        pool_manager,
        vec![hook],
        "buy",
    );

    let (class, family, known_gate) = if unlocker_is_known_generic {
        (SurfaceClass::Generic, None, GateState::Ungated)
    } else {
        // Only a non-generic unlocker pays for codehash lookups (cached
        // per-address after the first sighting, Task 4) and family
        // resolution (cached per-family after the first sighting).
        let fp = code_cache.fingerprint(rpc, &surface).await;
        let family = crate::venues::launchpad::fingerprint::family_hash(&surface, &fp);
        let (known_gate, adapter) = family_cache.resolve(store, family).await;
        (
            classify_surface(&fp, false, known_gate, adapter),
            Some(family),
            known_gate,
        )
    };

    // Confirmed gated families fail closed without simulating — including
    // those with an inventory tag (`GatedWithAdapter`). Fingerprint-only /
    // Suspected classifications still probe: fingerprints classify, never
    // refuse. Phase 1 cancelled: no adapter can execute, so a Confirmed
    // tag must never reopen the generic V4 sim.
    if let Some(learning_reason) = refuse_known_gated(&class, known_gate) {
        return V4GateResult {
            reason: fee_reject.unwrap_or(learning_reason),
            learning_reason,
            fill: None,
            sim_duration_ms: 0,
            surface: Some(surface),
            family_hash: family,
            class: Some(class),
        };
    }

    // Static hook risk (§5 Layer 1). Recorded, not gated on: a hook that can
    // rewrite swap amounts is exactly the case the round-trip sim below
    // exists to prove or disprove, so letting it pre-empt the sim would
    // reject pools the sim would have cleared. Turning this into an
    // executability gate belongs with C1, where V4 first becomes executable.
    let hook_risk = crate::venues::classify_hook(&key.hooks);

    let amount_in_wei = super::weth_to_wei(leader.size_weth);
    let sim_started_ms = now_unix_ms();
    let gate = match crate::venues::simulate_v4_round_trip(crate::venues::V4SimParams {
        rpc_url: rpc.to_string(),
        pool_manager,
        key,
        amount_in_wei,
    })
    .await
    {
        Ok(sim) => {
            let sim_duration_ms = now_unix_ms().saturating_sub(sim_started_ms);
            match v4_fill_from_sim(amount_in_wei, &sim) {
                Some(fill) => V4GateResult {
                    reason: V4_EXECUTION_UNSUPPORTED,
                    learning_reason: V4_EXECUTION_UNSUPPORTED,
                    fill: Some(fill),
                    sim_duration_ms,
                    surface: Some(surface.clone()),
                    family_hash: family,
                    class: Some(class.clone()),
                },
                // Sim ran, round trip failed — map buy-step gate shapes out of
                // the old unsellable blob; dust / missing failure stays unsellable.
                None => {
                    let learning_reason = sim
                        .failure
                        .as_ref()
                        .map(|f| v4_gate_reason_for_failure(f, hook))
                        .unwrap_or(V4_SIM_UNSELLABLE);
                    V4GateResult {
                        reason: learning_reason,
                        learning_reason,
                        fill: None,
                        sim_duration_ms,
                        surface: Some(surface.clone()),
                        family_hash: family,
                        class: Some(class.clone()),
                    }
                }
            }
        }
        Err(e) => {
            let sim_duration_ms = now_unix_ms().saturating_sub(sim_started_ms);
            tracing::warn!(token = %token_str, ?hook_risk, ?e, "v4 revm sim failed; falling back to mark-only telemetry");
            V4GateResult {
                reason: V4_SIM_ERROR,
                learning_reason: V4_SIM_ERROR,
                fill: None,
                sim_duration_ms,
                surface: Some(surface),
                family_hash: family,
                class: Some(class),
            }
        }
    };
    tracing::info!(
        token = %token_str,
        ?hook_risk,
        fee = key_fee(route),
        reason = fee_reject.unwrap_or(gate.reason),
        learning_reason = gate.learning_reason,
        haircut_bps = ?gate.haircut_bps(),
        sim_duration_ms = gate.sim_duration_ms,
        "observed v4 route"
    );
    // Capital reason may be fee_reject; learning_reason stays the sim/gate
    // taxonomy so high-fee + gate-shaped families still learn and alert.
    let result = V4GateResult {
        reason: fee_reject.unwrap_or(gate.reason),
        learning_reason: gate.learning_reason,
        ..gate
    };
    // Probe evidence must update the in-process cache immediately: the
    // durable upsert is fire-and-forget, and `resolve` already cached
    // `(Unknown, None)` before the sim ran. Only ExternalBuysDisabled
    // becomes Confirmed (fail closed); HookRejected stays Suspected.
    remember_gate_from_probe(family_cache, &result);
    result
}

/// Fail-closed reason for a family we have *proven* gated (Confirmed).
/// `None` means proceed to the generic probe sim — including fingerprint-only
/// / Suspected classifications (fingerprints classify, never refuse).
fn refuse_known_gated(
    class: &crate::venues::launchpad::SurfaceClass,
    known_gate: crate::venues::launchpad::GateState,
) -> Option<&'static str> {
    use crate::venues::launchpad::{GateState, SurfaceClass};
    if known_gate != GateState::Confirmed {
        return None;
    }
    match class {
        SurfaceClass::GatedWithAdapter(_) => Some(LAUNCHPAD_GATED_NOT_CALLABLE),
        SurfaceClass::GatedNoAdapter => Some(LAUNCHPAD_ADAPTER_MISSING),
        _ => None,
    }
}

/// Persist probe evidence into the in-process family cache. Only a decoded
/// `ExternalBuysDisabled` is proof (`Confirmed` → next buy fails closed);
/// a loose `HookRejected` address match is `Suspected` so the next buy still
/// re-probes. Durable upsert is async and mirrors this mapping.
fn remember_gate_from_probe(
    family_cache: &crate::venues::launchpad::FamilyClassCache,
    v4: &V4GateResult,
) {
    let gate = match v4.learning_reason {
        LAUNCHPAD_EXTERNAL_BUYS_DISABLED => crate::venues::launchpad::GateState::Confirmed,
        LAUNCHPAD_HOOK_REJECTED => crate::venues::launchpad::GateState::Suspected,
        _ => return,
    };
    let Some(family) = v4.family_hash else {
        return;
    };
    let adapter = match &v4.class {
        Some(crate::venues::launchpad::SurfaceClass::GatedWithAdapter(id)) => Some(id.clone()),
        _ => None,
    };
    family_cache.put(family, gate, adapter);
}

/// Telemetry-only upsert of an observed launchpad surface. Spawned after the
/// live-dispatch decision so it can never stall a capital path. Cache-hit
/// fingerprint refresh (no RPC) fills codehash columns when `family_hash` was
/// computed during classification.
#[allow(clippy::too_many_arguments)]
fn spawn_launchpad_surface_upsert(
    v4: &V4GateResult,
    store: &Store,
    events: &broadcast::Sender<String>,
    code_cache: &std::sync::Arc<crate::venues::launchpad::CodeCache>,
    rpc: &str,
    chain_id: u64,
    tx_hash: TxHash,
    size_weth: f64,
) {
    let (Some(surface), Some(family)) = (v4.surface.clone(), v4.family_hash) else {
        return;
    };
    let is_missed = v4.learning_reason.starts_with("launchpad_");
    let gate_state = gate_state_for_upsert(v4).as_str().to_string();
    let adapter_id = match &v4.class {
        Some(crate::venues::launchpad::SurfaceClass::GatedWithAdapter(id)) => Some(id.clone()),
        _ => None,
    };
    let (buy_ok_count, sell_ok_count) = if v4.fill.as_ref().is_some_and(|f| f.ok) {
        (1i64, 1i64)
    } else {
        (0, 0)
    };
    let missed_buy_count = if is_missed { 1i64 } else { 0 };
    let missed_notional_weth = if is_missed { size_weth } else { 0.0 };
    let store = store.clone();
    let events = events.clone();
    let code_cache = std::sync::Arc::clone(code_cache);
    let rpc = rpc.to_string();
    let chain_id = chain_id as i64;
    tokio::spawn(async move {
        let fp = code_cache.fingerprint(&rpc, &surface).await;
        let row = crate::store::launchpad::LaunchpadSurfaceRow {
            surface_hash: format!("{:#x}", surface.surface_hash()),
            family_hash: format!("{family:#x}"),
            tx_to: surface.tx_to.map(|a| format!("{a:#x}")).unwrap_or_default(),
            selector: surface
                .selector
                .map(|s| format!("0x{}", alloy::hex::encode(s)))
                .unwrap_or_default(),
            unlocker: surface.unlocker.map(|a| format!("{a:#x}")),
            unlocker_codehash: fp.unlocker_codehash.map(|h| format!("{h:#x}")),
            hooks: surface.hooks.iter().map(|h| format!("{h:#x}")).collect(),
            hook_codehash: fp.hook_codehash.map(|h| format!("{h:#x}")),
            gate_state,
            adapter_id,
            buy_ok_count,
            sell_ok_count,
            missed_buy_count,
            missed_notional_weth,
            example_tx: format!("{tx_hash:#x}"),
        };
        match store.upsert_launchpad_surface(chain_id, &row).await {
            Ok(true) if is_missed => {
                alert_new_launchpad_family(&events, &row);
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(?e, "launchpad surface upsert failed"),
        }
    });
}

/// One alert per newly discovered gated family, at first sighting. Emitted on
/// the existing PositionEvent → /ws → Telegram path, so no new transport.
fn alert_new_launchpad_family(
    events: &broadcast::Sender<String>,
    row: &crate::store::launchpad::LaunchpadSurfaceRow,
) {
    tracing::error!(
        family = %row.family_hash,
        tx_to = %row.tx_to,
        selector = %row.selector,
        unlocker = ?row.unlocker,
        example_tx = %row.example_tx,
        "LAUNCHPAD ALERT: new gated miss — buy entrypoint is not adapter-callable"
    );
    crate::execution::broadcast_event(
        events,
        &crate::execution::PositionEvent::LaunchpadSurfaceDiscovered {
            family_hash: row.family_hash.clone(),
            tx_to: row.tx_to.clone(),
            selector: row.selector.clone(),
            unlocker: row.unlocker.clone(),
            hooks: row.hooks.clone(),
            example_tx: row.example_tx.clone(),
            gate_state: row.gate_state.clone(),
        },
    );
}

fn gate_state_for_upsert(v4: &V4GateResult) -> crate::venues::launchpad::GateState {
    use crate::venues::launchpad::GateState;
    match v4.learning_reason {
        // Selector proof only — must match `gate_state_from_shape`.
        LAUNCHPAD_EXTERNAL_BUYS_DISABLED => GateState::Confirmed,
        // Address heuristic — suspicion for telemetry/alerts, still probes.
        LAUNCHPAD_HOOK_REJECTED => GateState::Suspected,
        LAUNCHPAD_ADAPTER_MISSING | LAUNCHPAD_GATED_NOT_CALLABLE => GateState::Confirmed,
        V4_EXECUTION_UNSUPPORTED | V4_LIVE_ENTERED if v4.fill.as_ref().is_some_and(|f| f.ok) => {
            GateState::Ungated
        }
        _ => GateState::Unknown,
    }
}

/// The route's static V4 fee, for logging only.
fn key_fee(route: &crate::venues::RouteDescriptor) -> Option<u32> {
    route.pool_key.as_ref().map(|k| k.fee)
}

/// Plan 2 warm-state simulation telemetry fields, carried from the sim site
/// to `record_unresolved_buy` without threading 11 individual `Option`s.
#[derive(Default)]
struct PlanSimFields {
    ws_to_plan_ms: Option<i64>,
    plan_to_sim_ms: Option<i64>,
    prefetch_duration_us: Option<i32>,
    evm_duration_us: Option<i32>,
    plan_sim_buy_ok: Option<bool>,
    plan_sim_sell_ok: Option<bool>,
    plan_sim_tokens_out: Option<String>,
    plan_sim_haircut_bps: Option<i32>,
    plan_sim_block: Option<i64>,
    plan_sim_duration_us: Option<i32>,
    plan_sim_reason: Option<String>,
}

impl PlanSimFields {
    /// Derive `our_revm_price_weth` from the warm sim's `tokens_out` when the
    /// buy succeeded, matching the same formula `observe_v4` uses.
    fn our_revm_price_weth(&self, leader: &crate::types::LeaderConfig) -> Option<f64> {
        if self.plan_sim_buy_ok != Some(true) {
            return None;
        }
        let tokens_str = self.plan_sim_tokens_out.as_ref()?;
        let tokens = tokens_str.parse::<f64>().ok()? / 1e18;
        if tokens <= 0.0 {
            return None;
        }
        let weth_in = super::weth_to_wei(leader.size_weth) as f64 / 1e18;
        Some(weth_in / tokens)
    }
}

/// Flatten an observed `ExecutionSurface` into the four `leader_trades`
/// surface columns (migration `0035`). `None` leaves those columns dark.
fn leader_trade_surface_columns(
    surface: Option<&crate::venues::launchpad::ExecutionSurface>,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<serde_json::Value>,
) {
    let Some(s) = surface else {
        return (None, None, None, None);
    };
    (
        s.tx_to.map(|a| format!("{a:#x}")),
        s.selector
            .map(|sel| format!("0x{}", alloy::hex::encode(sel))),
        s.unlocker.map(|a| format!("{a:#x}")),
        serde_json::to_value(s).ok(),
    )
}

/// Durably records a leader buy we classified correctly but couldn't
/// resolve a WETH pool for — so it shows up on the dashboard (with the
/// leader's own price for PnL context) and can be alerted on, instead of
/// disappearing at the `resolve_launch` early-return with only a debug log
/// (2026-07-24 finding). Never actionable: no pool means no simulated fill,
/// no gate, no copy.
#[allow(clippy::too_many_arguments)]
async fn record_unresolved_buy(
    store: &Store,
    leader: &crate::types::LeaderConfig,
    token_str: &str,
    leader_price_weth: f64,
    leader_size_weth: f64,
    leader_token_amount: f64,
    tx_hash: TxHash,
    arrival_ms: i64,
    ws_to_receipt_ms: i64,
    ws_to_classified_ms: i64,
    reason: &str,
    route: Option<&crate::venues::RouteDescriptor>,
    our_mark_price_weth: Option<f64>,
    our_revm_price_weth: Option<f64>,
    haircut_bps: Option<i32>,
    // `None` when reconstruction was not attempted, which is the honest
    // state for a trade whose route never resolved — distinct from an
    // attempt that failed, which carries a `plan_*` reason.
    plan: Option<Result<crate::venues::RoutePlanRecord, crate::venues::route_plan::PlanRejection>>,
    sim: PlanSimFields,
    ws_to_sim_ms: Option<i64>,
    ws_to_decision_ms: Option<i64>,
    surface: Option<&crate::venues::launchpad::ExecutionSurface>,
    detect_source: &'static str,
) {
    let (leader_tx_to, leader_tx_selector, leader_unlocker, execution_surface_json) =
        leader_trade_surface_columns(surface);
    let new_trade = NewLeaderTrade {
        leader: leader.address.clone(),
        token: token_str.to_string(),
        side: "buy".into(),
        actionable: false,
        leader_price_weth: Some(leader_price_weth),
        leader_size_weth: Some(leader_size_weth),
        our_mark_price_weth,
        our_revm_price_weth,
        haircut_bps,
        tx_hash: Some(format!("{tx_hash:#x}")),
        gate_reason: Some(reason.to_string()),
        ws_arrival_ms: Some(arrival_ms),
        ws_to_receipt_ms: Some(ws_to_receipt_ms),
        ws_to_classified_ms: Some(ws_to_classified_ms),
        ws_to_sim_ms,
        ws_to_decision_ms,
        our_size_weth: Some(leader.size_weth),
        venue: route.map(|r| r.venue.as_str().to_string()),
        resolve_source: route.map(|r| r.resolve_source.as_str().to_string()),
        route_confidence: route.map(|r| r.confidence.as_str().to_string()),
        route_json: route.and_then(|r| serde_json::to_value(r).ok()),
        leader_token_amount: Some(leader_token_amount),
        route_plan_reason: plan
            .as_ref()
            .and_then(|p| p.as_ref().err())
            .map(|e| e.as_str().to_string()),
        route_plan_json: plan
            .and_then(|p| p.ok())
            .and_then(|record| serde_json::to_value(record).ok()),
        ws_to_plan_ms: sim.ws_to_plan_ms,
        plan_to_sim_ms: sim.plan_to_sim_ms,
        prefetch_duration_us: sim.prefetch_duration_us,
        evm_duration_us: sim.evm_duration_us,
        plan_sim_buy_ok: sim.plan_sim_buy_ok,
        plan_sim_sell_ok: sim.plan_sim_sell_ok,
        plan_sim_tokens_out: sim.plan_sim_tokens_out,
        plan_sim_haircut_bps: sim.plan_sim_haircut_bps,
        plan_sim_block: sim.plan_sim_block,
        plan_sim_duration_us: sim.plan_sim_duration_us,
        plan_sim_reason: sim.plan_sim_reason,
        leader_tx_to,
        leader_tx_selector,
        leader_unlocker,
        execution_surface_json,
        detect_source: Some(detect_source.to_string()),
        ..Default::default()
    };
    if let Err(e) = store.record_leader_trade(&new_trade).await {
        tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "failed to persist unresolved-pool leader trade");
    }
}

/// Persist a V4 leader-trade row for live-entered / confirm-proposed paths
/// (actionable telemetry with plan + timing columns). Returns the new id.
#[allow(clippy::too_many_arguments)]
async fn record_v4_leader_trade(
    store: &Store,
    leader: &crate::types::LeaderConfig,
    token_str: &str,
    leader_price_weth: f64,
    leader_size_weth: f64,
    leader_token_amount: f64,
    tx_hash: TxHash,
    arrival_ms: i64,
    ws_to_receipt_ms: i64,
    ws_to_classified_ms: i64,
    reason: &str,
    route: &crate::venues::RouteDescriptor,
    our_mark_price_weth: Option<f64>,
    our_revm_price_weth: Option<f64>,
    haircut_bps: Option<i32>,
    plan: Option<&crate::venues::RoutePlanRecord>,
    sim: &PlanSimFields,
    ws_to_sim_ms: Option<i64>,
    ws_to_decision_ms: Option<i64>,
    actionable: bool,
    position_id: Option<i64>,
    ws_to_position_ms: Option<i64>,
    surface: Option<&crate::venues::launchpad::ExecutionSurface>,
    detect_source: &'static str,
) -> Option<i64> {
    let (leader_tx_to, leader_tx_selector, leader_unlocker, execution_surface_json) =
        leader_trade_surface_columns(surface);
    let new_trade = NewLeaderTrade {
        leader: leader.address.clone(),
        token: token_str.to_string(),
        side: "buy".into(),
        actionable,
        leader_price_weth: Some(leader_price_weth),
        leader_size_weth: Some(leader_size_weth),
        our_mark_price_weth,
        our_revm_price_weth,
        haircut_bps,
        tx_hash: Some(format!("{tx_hash:#x}")),
        gate_reason: Some(reason.to_string()),
        position_id,
        ws_arrival_ms: Some(arrival_ms),
        ws_to_receipt_ms: Some(ws_to_receipt_ms),
        ws_to_classified_ms: Some(ws_to_classified_ms),
        ws_to_sim_ms,
        ws_to_decision_ms,
        ws_to_position_ms,
        our_size_weth: Some(leader.size_weth),
        venue: Some(route.venue.as_str().to_string()),
        resolve_source: Some(route.resolve_source.as_str().to_string()),
        route_confidence: Some(route.confidence.as_str().to_string()),
        route_json: serde_json::to_value(route).ok(),
        leader_token_amount: Some(leader_token_amount),
        route_plan_json: plan.and_then(|r| serde_json::to_value(r).ok()),
        ws_to_plan_ms: sim.ws_to_plan_ms,
        plan_to_sim_ms: sim.plan_to_sim_ms,
        prefetch_duration_us: sim.prefetch_duration_us,
        evm_duration_us: sim.evm_duration_us,
        plan_sim_buy_ok: sim.plan_sim_buy_ok,
        plan_sim_sell_ok: sim.plan_sim_sell_ok,
        plan_sim_tokens_out: sim.plan_sim_tokens_out.clone(),
        plan_sim_haircut_bps: sim.plan_sim_haircut_bps,
        plan_sim_block: sim.plan_sim_block,
        plan_sim_duration_us: sim.plan_sim_duration_us,
        plan_sim_reason: sim.plan_sim_reason.clone(),
        leader_tx_to,
        leader_tx_selector,
        leader_unlocker,
        execution_surface_json,
        detect_source: Some(detect_source.to_string()),
        ..Default::default()
    };
    match store.record_leader_trade(&new_trade).await {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "failed to persist V4 leader trade");
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_buy_enrichment(
    trade_id: i64,
    rpc: String,
    http: chain::HttpProvider,
    store: Store,
    pool: Address,
    weth_is_token0: bool,
    leader_price_weth: f64,
    block_number: Option<u64>,
    arrival_ms: i64,
) {
    tokio::spawn(async move {
        let mark = shadow::layer_b_mark(&rpc, pool, weth_is_token0, leader_price_weth).await;
        let latency_ms = match block_number {
            Some(bn) => latency_ms_since_block(&http, bn, arrival_ms)
                .await
                .unwrap_or(None),
            None => None,
        };
        if let Err(e) = store
            .complete_leader_trade_enrichment(
                trade_id,
                mark.our_mark_price_weth,
                mark.slippage_bps,
                latency_ms,
                Some(now_unix_ms().saturating_sub(arrival_ms)),
            )
            .await
        {
            tracing::warn!(
                leader_trade = trade_id,
                ?e,
                "failed to complete leader trade enrichment"
            );
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn handle_sell(
    trade: &DecodedTrade,
    leader: &crate::types::LeaderConfig,
    rpc: &str,
    http: &chain::HttpProvider,
    store: &Store,
    registry: &ManagerRegistry,
    block_number: Option<u64>,
    arrival_ms: i64,
    tx_hash: TxHash,
    leader_addr: Address,
    receipt: &TransactionReceipt,
    weth: Address,
    factories: std::sync::Arc<Vec<Address>>,
    route_cache: std::sync::Arc<crate::venues::RouteCache>,
    allow_factory_scan_fallback: bool,
    pool_manager: Option<Address>,
) {
    let token_str = format!("{:#x}", trade.token).to_ascii_lowercase();

    // Resolve exact leader ownership before routing. A token-only send can
    // close another leader's or an unattributed scout position.
    let mirrors_exits = leader.mirrors_exits();
    if mirrors_exits {
        // B3 (2026-07-26 plan): `mirror_proportional`/`follow_leader` size
        // the mirror off the leader's OWN tracked remaining position rather
        // than always mirroring 100%. The balance query must run BEFORE
        // this sell's own `leader_trades` row is recorded (it isn't yet —
        // that happens in the backgrounded `enrich_sell` spawned below), so
        // it reads "balance immediately before this sell", not after.
        let pct = if leader.uses_proportional_mirror() {
            match store
                .leader_token_balance(&leader.address, &token_str)
                .await
            {
                Ok(prior_balance) => {
                    compute_mirror_pct(wei_to_ether(trade.token_amount_wei), prior_balance)
                }
                Err(e) => {
                    tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "failed to read leader token balance; falling back to a full-exit mirror");
                    FULL_EXIT_PCT
                }
            }
        } else {
            FULL_EXIT_PCT
        };
        match store
            .open_position_ids_for_leader_token(&token_str, &leader.address)
            .await
        {
            Ok(position_ids) => {
                let mut sent = 0usize;
                for position_id in position_ids {
                    if registry.try_send(position_id, execution::ManagerCommand::LeaderSell { pct })
                    {
                        sent += 1;
                    }
                }
                if sent == 0 {
                    tracing::debug!(leader = %leader.handle, token = %token_str, "leader sold but has no reachable attributed position — nothing to mirror");
                }
            }
            Err(e) => {
                tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "failed to resolve attributed positions; refusing an unsafe token-only mirror");
            }
        }
    } // else: `backstop_only` — rely on the normal exit policy alone.

    // Cluster peer dispatch: this leader is the *other* wallet on some
    // cluster_hold bags. Always proportional (B3) — independent of this
    // leader's solo exit_mode / mirrors_exits.
    {
        let peer_pct = match store
            .leader_token_balance(&leader.address, &token_str)
            .await
        {
            Ok(prior_balance) => {
                compute_mirror_pct(wei_to_ether(trade.token_amount_wei), prior_balance)
            }
            Err(e) => {
                tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "cluster peer: failed to read leader token balance; falling back to full-exit mirror");
                FULL_EXIT_PCT
            }
        };
        match store
            .open_cluster_peer_position_ids(&token_str, &leader.address)
            .await
        {
            Ok(peer_ids) => {
                for position_id in peer_ids {
                    if !registry.try_send(
                        position_id,
                        execution::ManagerCommand::LeaderSell { pct: peer_pct },
                    ) {
                        tracing::debug!(
                            leader = %leader.handle,
                            token = %token_str,
                            position = position_id,
                            "cluster peer sell: manager not registered"
                        );
                    }
                }
            }
            Err(e) => {
                tracing::warn!(leader = %leader.handle, token = %token_str, ?e, "failed to resolve cluster peer positions");
            }
        }
    }

    // Display-only attribution for the "Copied trades" dashboard panel: link
    // this sell to the most recent position (open OR closed) we ever
    // attributed to this leader/token pair, so `list_leader_trades` can
    // filter out sells that never corresponded to anything we copied (a
    // leader selling a token we never followed them into is just noise on
    // that panel — see the 2026-07-24 "exclude unlinked sells" request).
    // Independent of `mirrors_exits`: a `backstop_only` leader still gets its
    // sells attributed if we happen to hold/have held the same token.
    let linked_position_id = store
        .latest_position_id_for_leader_token(&token_str, &leader.address)
        .await
        .unwrap_or_else(|e| {
            tracing::debug!(leader = %leader.handle, token = %token_str, ?e, "sell-linking lookup failed; logging as unlinked");
            None
        });

    let trade = *trade;
    let leader = leader.clone();
    let rpc = rpc.to_owned();
    let http = http.clone();
    let store = store.clone();
    let receipt = receipt.clone();
    tokio::spawn(async move {
        enrich_sell(
            trade,
            leader,
            rpc,
            http,
            store,
            token_str,
            block_number,
            arrival_ms,
            tx_hash,
            leader_addr,
            mirrors_exits,
            linked_position_id,
            receipt,
            weth,
            factories,
            route_cache,
            allow_factory_scan_fallback,
            pool_manager,
        )
        .await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn enrich_sell(
    trade: DecodedTrade,
    leader: crate::types::LeaderConfig,
    rpc: String,
    http: chain::HttpProvider,
    store: Store,
    token_str: String,
    block_number: Option<u64>,
    arrival_ms: i64,
    tx_hash: TxHash,
    leader_addr: Address,
    allow_trace: bool,
    linked_position_id: Option<i64>,
    receipt: TransactionReceipt,
    weth: Address,
    factories: std::sync::Arc<Vec<Address>>,
    route_cache: std::sync::Arc<crate::venues::RouteCache>,
    allow_factory_scan_fallback: bool,
    pool_manager: Option<Address>,
) {
    // Venue-agnostic route tagging for the sell leg (2026-07-24 plan §6
    // finding, fixed 2026-07-26): historically only buys ever called
    // `resolve_route`, so every sell row had `venue = NULL` regardless of
    // which venue it actually traded through — this made exit-side venue
    // analytics (and V4 sell visibility) blind by construction, not by any
    // V4-specific gap. The receipt is already in hand (fetched for
    // classification), so this adds no discovery RPC on the common
    // cache/registry-hit path, matching the buy path's cost profile.
    let sell_route = match super::resolve::resolve_route(
        &rpc,
        &factories,
        &store,
        &route_cache,
        &token_str,
        leader_addr,
        weth,
        &receipt,
        false, // is_buy
        allow_factory_scan_fallback,
        pool_manager,
        None, // symbol fill is buy-path / ingestion; sell tagging is venue-only
    )
    .await
    {
        Ok(super::resolve::ResolveOutcome::Executable(_, route)) => Some(route),
        Ok(super::resolve::ResolveOutcome::Observed(route)) => Some(route),
        Ok(super::resolve::ResolveOutcome::NotFound) => None,
        Err(e) => {
            tracing::debug!(leader = %leader.handle, token = %token_str, ?e, "sell-side resolve_route failed; logging sell without venue tagging");
            None
        }
    };

    let latency_ms = match block_number {
        Some(bn) => match latency_ms_since_block(&http, bn, arrival_ms).await {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!(%tx_hash, ?e, "block timestamp fetch failed; logging trade without latency_ms");
                None
            }
        },
        None => None,
    };

    // Unknown proceeds remain `None` if tracing fails. Backstop-only leaders
    // do not justify the expensive optional trace because no exit is mirrored.
    let weth_amount_wei = match trade.weth_amount_wei {
        Some(value) => Some(value),
        None if allow_trace => fetch_native_payout_via_trace(&http, tx_hash, leader_addr).await,
        None => None,
    };
    let size_weth = weth_amount_wei.map(wei_to_ether);
    let token_amount = wei_to_ether(trade.token_amount_wei);
    let leader_price_weth = size_weth
        .filter(|_| token_amount > 0.0)
        .map(|size| size / token_amount);

    // Layer B only for sells in M1 — no Layer A (would need an open shadow
    // position sized correctly to sim a sell against; deferred).
    let b_mark = match leader_price_weth {
        Some(price) => match store.get_launch(&token_str).await {
            Ok(Some(l)) => match l.pool_address.parse::<Address>() {
                Ok(pool) => shadow::layer_b_mark(&rpc, pool, l.weth_is_token0, price).await,
                Err(_) => shadow::BMark {
                    our_mark_price_weth: None,
                    slippage_bps: None,
                },
            },
            _ => shadow::BMark {
                our_mark_price_weth: None,
                slippage_bps: None,
            },
        },
        None => shadow::BMark {
            our_mark_price_weth: None,
            slippage_bps: None,
        },
    };

    tracing::info!(leader = %leader.handle, token = %token_str, ?size_weth, ?leader_price_weth, slippage_bps = ?b_mark.slippage_bps, ?latency_ms, "leader sell observed");

    shadow::log_trade(
        &store,
        NewLeaderTrade {
            leader: leader.address.clone(),
            token: token_str.clone(),
            side: "sell".into(),
            actionable: false,
            leader_price_weth,
            leader_size_weth: size_weth,
            our_mark_price_weth: b_mark.our_mark_price_weth,
            slippage_bps: b_mark.slippage_bps,
            latency_ms,
            position_id: linked_position_id,
            tx_hash: Some(format!("{tx_hash:#x}")),
            venue: sell_route.as_ref().map(|r| r.venue.as_str().to_string()),
            resolve_source: sell_route
                .as_ref()
                .map(|r| r.resolve_source.as_str().to_string()),
            route_confidence: sell_route
                .as_ref()
                .map(|r| r.confidence.as_str().to_string()),
            route_json: sell_route
                .as_ref()
                .and_then(|r| serde_json::to_value(r).ok()),
            leader_token_amount: Some(token_amount),
            ..Default::default()
        },
    )
    .await;
}

/// The supervised task entry point. `main.rs`'s `STRATEGY=copytrade` branch
/// wraps this in a closure per `spawn_supervised`'s `Fn(Heartbeat) -> Future`
/// contract, cloning every dependency in (all `Clone`/`Arc`, cheap).
///
/// Reconnect loop mirrors `chain::ingestion::stream_logs`/`chain::swaps::
/// stream_pool_swaps`'s established pattern exactly (fixed 500ms backoff, no
/// reorg handling) — same known limitations, not a new gap introduced here.
///
/// The roster is snapshotted once per connection. Mutations advance
/// `RosterState`'s generation and make `run_connected` return immediately so
/// the next connection rebuilds both filters and the leader config snapshot.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    cfg: Config,
    store: Store,
    events: broadcast::Sender<String>,
    control: std::sync::Arc<ControlState>,
    registry: ManagerRegistry,
    roster: std::sync::Arc<RosterState>,
    // B1 (2026-07-26 copytrade-paper-to-live plan): `None` when
    // `HOT_WALLET_KEY` is unset — keeps this watcher paper-only, exactly as
    // before B1, all the way down to `copy_enter`'s wallet-presence check.
    wallet: Option<(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    heartbeat: Heartbeat,
) {
    let rpc = execution::pick_rpc(&cfg);
    let weth: Address = detector::WETH
        .parse()
        .expect("WETH const is a valid address");
    let mut factories: Vec<Address> = vec![detector::V3_FACTORY
        .parse()
        .expect("V3_FACTORY const is a valid address")];
    for extra in cfg.copy_extra_v3_factories.split(',') {
        let extra = extra.trim();
        if extra.is_empty() {
            continue;
        }
        match extra.parse::<Address>() {
            Ok(a) => factories.push(a),
            Err(e) => {
                tracing::warn!(%extra, ?e, "COPY_EXTRA_V3_FACTORIES: skipping unparseable address")
            }
        }
    }
    let factories = std::sync::Arc::new(factories);
    let route_cache = std::sync::Arc::new(crate::venues::RouteCache::new());
    let sim_cache = std::sync::Arc::new(crate::venues::SimStateCache::new());
    let code_cache = std::sync::Arc::new(crate::venues::launchpad::CodeCache::default());
    let family_cache = std::sync::Arc::new(crate::venues::launchpad::FamilyClassCache::default());
    let mut roster_changes = roster.subscribe();
    let buy_permits = std::sync::Arc::new(Semaphore::new(MAX_IN_FLIGHT_BUYS));

    loop {
        roster_changes.borrow_and_update();
        let active = roster.active_leaders();
        if active.is_empty() {
            tracing::warn!("leader_watcher: roster is empty (no enabled leaders); idling — configure COPY_LEADERS or add a leader via the dashboard (M4)");
            heartbeat.beat();
            tokio::select! {
                _ = tokio::time::sleep(HEARTBEAT_TICK) => {}
                _ = roster_changes.changed() => {
                    tracing::info!("leader_watcher: roster changed while idle");
                }
            }
            continue;
        }
        let leaders: HashMap<Address, crate::types::LeaderConfig> = active
            .into_iter()
            .filter_map(|l| l.address.parse::<Address>().ok().map(|a| (a, l)))
            .collect();

        match run_connected(
            &cfg.alchemy_ws,
            &rpc,
            weth,
            &leaders,
            &cfg,
            &store,
            &events,
            &control,
            &registry,
            std::sync::Arc::clone(&factories),
            std::sync::Arc::clone(&route_cache),
            std::sync::Arc::clone(&sim_cache),
            std::sync::Arc::clone(&code_cache),
            std::sync::Arc::clone(&family_cache),
            wallet.as_ref(),
            &heartbeat,
            &mut roster_changes,
            &buy_permits,
        )
        .await
        {
            Ok(()) => {}
            Err(e) => tracing::error!(?e, "leader_watcher: connect/subscribe failed"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_dedup_tracks_in_flight_complete_and_abort() {
        let mut d = TxDedup::new();
        let h = B256::from([1u8; 32]);
        assert!(d.try_begin(h));
        assert!(
            !d.try_begin(h),
            "in-flight work must suppress the second subscription"
        );
        d.abort(h);
        assert!(d.try_begin(h), "failed receipt work must be retryable");
        d.complete(h);
        assert!(!d.try_begin(h), "completed transactions stay suppressed");
    }

    #[test]
    fn tx_dedup_feed_winner_suppresses_alchemy_duplicate() {
        // Whichever source calls try_begin first owns the trade — feed is
        // primary, Alchemy is fallback; duplicates must not double-handle.
        let mut d = TxDedup::new();
        let h = B256::from([7u8; 32]);
        assert!(d.try_begin(h), "feed detection begins");
        assert!(
            !d.try_begin(h),
            "alchemy log for the same hash must be dropped"
        );
        d.complete(h);
        assert!(!d.try_begin(h));
    }

    #[test]
    fn detect_source_labels() {
        assert_eq!(DetectSource::Feed.as_str(), "feed");
        assert_eq!(DetectSource::Alchemy.as_str(), "alchemy");
    }

    fn addr(byte: u8) -> Address {
        let mut bytes = [0u8; 20];
        bytes[19] = byte;
        Address::from(bytes)
    }

    #[test]
    fn decide_trade_plain_buy_is_a_buy() {
        let token = addr(1);
        let deltas = HashMap::from([(token, (500u128, 0u128))]); // token in, nothing out
        let trade = decide_trade(0, 1_000, &deltas, || panic!("not ambiguous"))
            .expect("should classify as buy");
        assert_eq!(trade.side, Side::Buy);
        assert_eq!(trade.token, token);
        assert_eq!(trade.token_amount_wei, 500);
        assert_eq!(trade.weth_amount_wei, Some(1_000));
    }

    #[test]
    fn decide_trade_plain_sell_is_a_sell() {
        let token = addr(1);
        let deltas = HashMap::from([(token, (0u128, 500u128))]); // token out, nothing in
        let trade = decide_trade(1_000, 0, &deltas, || panic!("not ambiguous"))
            .expect("should classify as sell");
        assert_eq!(trade.side, Side::Sell);
        assert_eq!(trade.token, token);
    }

    #[test]
    fn decide_trade_pure_transfer_in_or_out_is_noise() {
        // WETH moved but no other token did at all — a plain wallet-to-wallet
        // WETH transfer, not a swap.
        assert!(decide_trade(1_000, 0, &HashMap::new(), || {}).is_none());
        assert!(decide_trade(0, 1_000, &HashMap::new(), || {}).is_none());
    }

    #[test]
    fn decide_trade_lp_add_is_not_misclassified_as_a_buy_of_the_lp_token() {
        // WETH out (liquidity contribution) + tokenX out (same direction —
        // never a buy candidate) + LP share token in (looks like a "buy" in
        // isolation, but the one-way tokenX leg alongside it gives it away).
        let token_x = addr(1);
        let lp_token = addr(2);
        let deltas = HashMap::from([
            (token_x, (0u128, 2_000u128)), // out only
            (lp_token, (300u128, 0u128)),  // in only — would be the naive "candidate"
        ]);
        assert!(decide_trade(0, 1_000, &deltas, || {}).is_none());
    }

    #[test]
    fn decide_trade_lp_remove_is_not_misclassified_as_a_sell_of_the_lp_token() {
        // LP share token out (redeemed) + WETH in + underlying tokenY in —
        // the one-way tokenY leg alongside it gives away that this isn't a
        // clean sell of the LP token for WETH alone.
        let lp_token = addr(2);
        let token_y = addr(3);
        let deltas = HashMap::from([
            (lp_token, (0u128, 300u128)), // out only — would be the naive "candidate"
            (token_y, (400u128, 0u128)),  // in only
        ]);
        assert!(decide_trade(1_000, 0, &deltas, || {}).is_none());
    }

    #[test]
    fn decide_trade_multihop_passthrough_token_does_not_block_classification() {
        // A multi-hop route's intermediate token shows up with BOTH in>0 and
        // out>0 (received then forwarded) — that's a pass-through, not a
        // one-way leg, and must not block classifying the real candidate.
        let intermediate = addr(1);
        let final_token = addr(2);
        let deltas = HashMap::from([
            (intermediate, (700u128, 700u128)), // routed through, net zero
            (final_token, (1_000u128, 0u128)),  // the actual destination of the hop
        ]);
        let trade = decide_trade(0, 1_000, &deltas, || {}).expect("should still classify as buy");
        assert_eq!(trade.token, final_token);
    }

    #[test]
    fn decide_trade_rejects_multiple_one_way_buy_targets_as_ambiguous() {
        // Two genuinely one-way-in tokens alongside a WETH-out leg — a
        // multi-target batch swap, not a single attributable buy. Must fail
        // closed (2026-07-24 tightening) instead of picking the larger one.
        let mut ambiguous_called = false;
        let deltas = HashMap::from([(addr(1), (500u128, 0u128)), (addr(2), (700u128, 0u128))]);
        let trade = decide_trade(0, 1_000, &deltas, || ambiguous_called = true);
        assert!(trade.is_none());
        assert!(ambiguous_called);
    }

    #[test]
    fn decide_trade_rejects_multiple_one_way_sell_targets_as_ambiguous() {
        let mut ambiguous_called = false;
        let deltas = HashMap::from([(addr(1), (0u128, 500u128)), (addr(2), (0u128, 700u128))]);
        let trade = decide_trade(1_000, 0, &deltas, || ambiguous_called = true);
        assert!(trade.is_none());
        assert!(ambiguous_called);
    }

    #[test]
    fn decide_trade_native_funded_single_target_buy_shape() {
        // HOOD/Stockcoin shape: native ETH funds the buy (weth_out passed in
        // as the native value by the caller), exactly one one-way-in token.
        let token = addr(7);
        let deltas = HashMap::from([(token, (900u128, 0u128))]);
        let trade = decide_trade(0, 1_500, &deltas, || panic!("not ambiguous"))
            .expect("single native-funded target should classify as a buy");
        assert_eq!(trade.side, Side::Buy);
        assert_eq!(trade.token, token);
    }

    /// Builds a receipt carrying `PoolManager.Swap` logs with the given
    /// swapper-side deltas, ABI-encoded as V4 does (sign-extended `int128`).
    fn v4_receipt(pool_manager: Address, swaps: &[(i128, i128)]) -> TransactionReceipt {
        let logs = swaps
            .iter()
            .map(|(a0, a1)| {
                let mut data = Vec::with_capacity(64);
                for amount in [*a0, *a1] {
                    data.extend_from_slice(&[if amount < 0 { 0xffu8 } else { 0x00u8 }; 16]);
                    data.extend_from_slice(&amount.to_be_bytes());
                }
                Log {
                    inner: alloy::primitives::Log {
                        address: pool_manager,
                        data: alloy::primitives::LogData::new_unchecked(
                            vec![
                                alloy::primitives::b256!(
                                    "40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f"
                                ),
                                B256::from([7u8; 32]),
                            ],
                            alloy::primitives::Bytes::from(data),
                        ),
                    },
                    ..Default::default()
                }
            })
            .collect();
        TransactionReceipt {
            inner: alloy::consensus::ReceiptEnvelope::Eip1559(alloy::consensus::ReceiptWithBloom {
                receipt: alloy::consensus::Receipt {
                    status: true.into(),
                    cumulative_gas_used: 0,
                    logs,
                },
                logs_bloom: Default::default(),
            }),
            transaction_hash: B256::ZERO,
            transaction_index: None,
            block_hash: None,
            block_number: None,
            gas_used: 0,
            effective_gas_price: 0,
            blob_gas_used: None,
            blob_gas_price: None,
            from: Address::ZERO,
            to: None,
            contract_address: None,
            state_root: None,
            authorization_list: None,
        }
    }

    /// The two swap logs and the resulting token credit from RIP buy
    /// `0xeba203a58d4ec1210ced0ce4d0ea250311ef7cc8f815d8a37404a4c62588d25a`
    /// (leader NΞO, 2026-07-27) — a buy the classifier dropped entirely
    /// because `tx.value` was 0 and no WETH `Transfer` existed.
    const RIP_SWAPS: [(i128, i128); 2] = [
        (-8_500_000_000_000_000, 233_771_933_907_000_000_000_000),
        (85_050_000_000_000, -2_337_719_339_070_000_000_000),
    ];
    const RIP_TOKEN_CREDITED: u128 = 231_434_214_567_930_000_000_000;
    /// GMGN independently reports this buy's cost as 0.008415 ETH.
    const RIP_ETH_PAID: u128 = 8_414_950_000_000_000;

    #[test]
    fn v4_native_quote_recovers_a_smart_wallet_funded_buy_from_logs_alone() {
        let pm = addr(99);
        let receipt = v4_receipt(pm, &RIP_SWAPS);
        let deltas = HashMap::from([(addr(1), (RIP_TOKEN_CREDITED, 0u128))]);
        assert_eq!(
            v4_native_quote_paid(&receipt, Some(pm), &deltas),
            Some(RIP_ETH_PAID)
        );
    }

    #[test]
    fn v4_native_quote_is_skipped_when_no_pool_manager_is_configured() {
        let receipt = v4_receipt(addr(99), &RIP_SWAPS);
        let deltas = HashMap::from([(addr(1), (RIP_TOKEN_CREDITED, 0u128))]);
        assert_eq!(v4_native_quote_paid(&receipt, None, &deltas), None);
    }

    #[test]
    fn v4_native_quote_refuses_when_a_second_erc20_moved() {
        // A second ERC-20 in the receipt means the pool's other currency may
        // BE that token, so the negative side is not necessarily ETH. Sizing
        // a buy off it would misprice the entry by whatever that token is
        // worth, so this must fail closed.
        let pm = addr(99);
        let receipt = v4_receipt(pm, &RIP_SWAPS);
        let deltas = HashMap::from([
            (addr(1), (RIP_TOKEN_CREDITED, 0u128)),
            (addr(2), (0u128, 5_000u128)),
        ]);
        assert_eq!(v4_native_quote_paid(&receipt, Some(pm), &deltas), None);
    }

    #[test]
    fn v4_native_quote_refuses_when_the_token_side_does_not_reconcile() {
        // Multi-hop, an unaccounted skim, or a pool we misread — the credited
        // amount no longer proves which side of the swap is the quote.
        let pm = addr(99);
        let receipt = v4_receipt(pm, &RIP_SWAPS);
        let deltas = HashMap::from([(addr(1), (RIP_TOKEN_CREDITED - 1, 0u128))]);
        assert_eq!(v4_native_quote_paid(&receipt, Some(pm), &deltas), None);
    }

    #[test]
    fn v4_native_quote_refuses_a_token_that_also_left_the_wallet() {
        let pm = addr(99);
        let receipt = v4_receipt(pm, &RIP_SWAPS);
        let deltas = HashMap::from([(addr(1), (RIP_TOKEN_CREDITED, 1u128))]);
        assert_eq!(
            v4_native_quote_paid(&receipt, Some(pm), &deltas),
            None,
            "a pass-through leg is not a clean one-way buy"
        );
    }

    #[test]
    fn v4_native_quote_handles_a_token0_quoted_pool() {
        // Same trade with the currencies sorted the other way round: the
        // token is currency0 and native ETH is currency1.
        let pm = addr(99);
        let receipt = v4_receipt(
            pm,
            &[
                (RIP_SWAPS[0].1, RIP_SWAPS[0].0),
                (RIP_SWAPS[1].1, RIP_SWAPS[1].0),
            ],
        );
        let deltas = HashMap::from([(addr(1), (RIP_TOKEN_CREDITED, 0u128))]);
        assert_eq!(
            v4_native_quote_paid(&receipt, Some(pm), &deltas),
            Some(RIP_ETH_PAID)
        );
    }

    #[test]
    fn v4_native_quote_refuses_a_sell_shaped_receipt() {
        // Both sides positive-for-the-token would mean the leader received
        // token AND quote: not a buy this function can size.
        let pm = addr(99);
        let receipt = v4_receipt(pm, &[(1_000, RIP_TOKEN_CREDITED as i128)]);
        let deltas = HashMap::from([(addr(1), (RIP_TOKEN_CREDITED, 0u128))]);
        assert_eq!(v4_native_quote_paid(&receipt, Some(pm), &deltas), None);
    }

    #[test]
    fn decide_sell_signal_finds_plain_one_way_out_token() {
        let token = addr(1);
        let deltas = HashMap::from([(token, (0u128, 500u128))]);
        let (found, out_amt) = decide_sell_signal(&deltas).expect("should find a sell signal");
        assert_eq!(found, token);
        assert_eq!(out_amt, 500);
    }

    #[test]
    fn decide_sell_signal_ignores_lp_remove_shaped_tx() {
        // LP share token out (one-way) + underlying tokenY in (one-way) —
        // same LP-remove shape `decide_trade`'s sell branch guards against.
        let lp_token = addr(2);
        let token_y = addr(3);
        let deltas = HashMap::from([(lp_token, (0u128, 300u128)), (token_y, (400u128, 0u128))]);
        assert!(decide_sell_signal(&deltas).is_none());
    }

    #[test]
    fn decide_sell_signal_ignores_passthrough_and_pure_transfer_in() {
        // A pass-through token (both legs > 0) and a pure transferIn (only
        // `in > 0`) shouldn't register as a sell candidate.
        let passthrough = addr(1);
        let transfer_in = addr(2);
        let deltas = HashMap::from([
            (passthrough, (700u128, 700u128)),
            (transfer_in, (400u128, 0u128)),
        ]);
        assert!(decide_sell_signal(&deltas).is_none());
    }

    #[test]
    fn decide_sell_signal_requires_no_weth_signal_unlike_decide_trade() {
        // This is exactly the case `decide_trade`'s sell branch (gated on
        // `weth_in > 0`) misses — no WETH movement visible at all, e.g. a
        // native-ETH/internal-call payout — but `decide_sell_signal` still
        // finds the token-out signal on its own.
        let token = addr(1);
        let deltas = HashMap::from([(token, (0u128, 500u128))]);
        assert!(decide_trade(0, 0, &deltas, || {}).is_none());
        assert!(decide_sell_signal(&deltas).is_some());
    }

    #[test]
    fn sell_fallback_rejects_pure_transfer_out_without_swap_evidence() {
        let token = addr(1);
        let deltas = HashMap::from([(token, (0u128, 500u128))]);
        assert!(decide_sell_fallback(0, 0, false, &deltas, 0).is_none());
    }

    #[test]
    fn sell_fallback_accepts_native_settled_swap_shape_with_unknown_proceeds() {
        let token = addr(1);
        let deltas = HashMap::from([(token, (0u128, 500u128))]);
        let trade = decide_sell_fallback(0, 0, true, &deltas, 0)
            .expect("swap evidence should admit fallback");
        assert_eq!(trade.side, Side::Sell);
        assert_eq!(trade.token, token);
        assert_eq!(trade.weth_amount_wei, None);
    }

    #[test]
    fn sell_fallback_uses_receipt_weth_swap_notional_when_present() {
        let token = addr(1);
        let deltas = HashMap::from([(token, (0u128, 500u128))]);
        let trade = decide_sell_fallback(0, 0, true, &deltas, 182_505_522_354_702_758)
            .expect("swap evidence + notional should admit fallback");
        assert_eq!(trade.weth_amount_wei, Some(182_505_522_354_702_758));
    }

    #[test]
    fn sell_fallback_rejects_weth_out_plus_token_out_composite() {
        let token = addr(1);
        let deltas = HashMap::from([(token, (0u128, 500u128))]);
        assert!(decide_sell_fallback(0, 1_000, true, &deltas, 0).is_none());
    }

    #[test]
    fn decide_sell_signal_rejects_multiple_one_way_out_tokens() {
        let deltas = HashMap::from([(addr(1), (0u128, 500u128)), (addr(2), (0u128, 600u128))]);
        assert!(decide_sell_signal(&deltas).is_none());
    }

    #[test]
    fn max_native_value_to_picks_largest_nested_payment_not_sum() {
        let leader = addr(9);
        let frame = serde_json::json!({
            "to": "0x0000000000000000000000000000000000000001",
            "value": "0x0",
            "calls": [
                {"to": format!("{leader:#x}"), "value": "0x64"},
                {
                    "to": "0x0000000000000000000000000000000000000002",
                    "value": "0x0",
                    "calls": [{"to": format!("{leader:#x}"), "value": "0x32"}]
                }
            ]
        });
        assert_eq!(max_native_value_to(&frame, leader), 0x64);
    }

    #[test]
    fn max_native_value_to_ignores_calls_not_paying_the_leader() {
        let leader = addr(9);
        let frame = serde_json::json!({
            "to": "0x0000000000000000000000000000000000000001",
            "value": "0x64"
        });
        assert_eq!(max_native_value_to(&frame, leader), 0);
    }

    #[test]
    fn max_native_value_to_accepts_numeric_values_and_mixed_case_addresses() {
        let leader = addr(9);
        let frame = serde_json::json!({
            "to": format!("{leader:#X}"),
            "value": 42
        });
        assert_eq!(max_native_value_to(&frame, leader), 42);
    }

    #[test]
    fn parse_trace_value_handles_hex_decimal_and_rejects_float() {
        assert_eq!(
            parse_trace_value(&serde_json::json!("0xffffffffffffffffffffffffffffffff")),
            Some(u128::MAX)
        );
        assert_eq!(
            parse_trace_value(&serde_json::json!(u64::MAX)),
            Some(u64::MAX as u128)
        );
        assert_eq!(
            parse_trace_value(&serde_json::json!(
                "340282366920938463463374607431768211455"
            )),
            Some(u128::MAX)
        );
        assert_eq!(parse_trace_value(&serde_json::json!(1.5)), None);
        assert_eq!(parse_trace_value(&serde_json::json!("")), None);
    }

    #[test]
    fn latency_ms_from_measures_wall_clock_gap_to_block_time() {
        // Block mined at unix second 1000, we found out 1.5s later (wall clock).
        assert_eq!(latency_ms_from(1_001_500, 1_000), 1_500);
    }

    #[test]
    fn latency_ms_from_clamps_second_rounding_skew_to_zero() {
        // Arrival is 200ms "before" the block's second-granular timestamp —
        // quantization noise, not real negative latency.
        assert_eq!(latency_ms_from(1_000_800, 1_001), 0);
    }

    #[test]
    fn tx_dedup_evicts_oldest_past_capacity() {
        let mut d = TxDedup::new();
        for i in 0..(TX_DEDUP_CAP + 10) {
            let mut bytes = [0u8; 32];
            bytes[0..8].copy_from_slice(&(i as u64).to_be_bytes());
            let hash = B256::from(bytes);
            assert!(d.try_begin(hash));
            d.complete(hash);
        }
        assert!(d.order.len() <= TX_DEDUP_CAP);
        // The very first hash inserted should have been evicted by now.
        let mut first = [0u8; 32];
        first[0..8].copy_from_slice(&0u64.to_be_bytes());
        assert!(!d.completed.contains(&B256::from(first)));
    }

    // ---- B3 proportional leader-sell mirroring -----------------------------

    #[test]
    fn compute_mirror_pct_no_baseline_fails_safe_to_full_exit() {
        // No tracked buy history for this (leader, token) pair at all.
        assert_eq!(compute_mirror_pct(100.0, 0.0), FULL_EXIT_PCT);
        // A buggy/negative tally (shouldn't happen, but defensive).
        assert_eq!(compute_mirror_pct(100.0, -5.0), FULL_EXIT_PCT);
    }

    #[test]
    fn compute_mirror_pct_one_and_done_sell_is_a_full_exit() {
        // The leader sold their entire tracked balance in one tx — the 78%
        // "one-and-done" case from the plan's sell-tx-count table.
        assert_eq!(compute_mirror_pct(1_000.0, 1_000.0), FULL_EXIT_PCT);
    }

    #[test]
    fn compute_mirror_pct_partial_trim_mirrors_the_fraction() {
        // Sold 25% of their tracked balance, plenty left (75%) — a real
        // proportional trim, not a floor case.
        assert_eq!(compute_mirror_pct(250.0, 1_000.0), 25);
    }

    #[test]
    fn compute_mirror_pct_rounds_up_asymmetrically() {
        // 1/3 = 33.33...% — must round UP to 34, never down to 33 (the plan's
        // explicit "prefer selling slightly more" instruction).
        assert_eq!(compute_mirror_pct(1.0, 3.0), 34);
    }

    #[test]
    fn compute_mirror_pct_upgrades_to_full_exit_when_leader_effectively_out() {
        // Leaves 4% of the pre-sell balance — below
        // LEADER_EFFECTIVELY_OUT_FRACTION (5%) — so this and every remaining
        // sliver mirrors as a full exit rather than a string of tiny partials.
        assert_eq!(compute_mirror_pct(960.0, 1_000.0), FULL_EXIT_PCT);
    }

    #[test]
    fn compute_mirror_pct_bleed_out_tail_stays_proportional_until_the_floor() {
        // A 52-sell bleed-out (the plan's tail case): each early sell is a
        // small, healthy proportional trim...
        assert_eq!(compute_mirror_pct(10.0, 1_000.0), 1);
        // ...but once cumulative sells have worn the leader's position down
        // to where this sell's own remainder dips under the 5% floor, the
        // next one flips to a full exit instead of mirroring 52 tiny
        // partials of our own.
        assert_eq!(compute_mirror_pct(39.0, 40.0), FULL_EXIT_PCT);
    }

    // ---- B4 fresh-capital scale-in cap -------------------------------------

    #[test]
    fn fresh_capital_cap_allows_scale_ins_under_the_multiple() {
        // Entry (1x) + one scale-in (2x total) is still under a 3x cap.
        assert!(!fresh_capital_cap_reached(0.006, 0.006, 3.0));
    }

    #[test]
    fn fresh_capital_cap_allows_the_add_that_reaches_exactly_the_cap() {
        // Two prior adds (2x) + this one (3x total) lands exactly on the 3x
        // ceiling — the plan's own worked example (0.006 WETH x 3 = 0.018) —
        // and must not be rejected for merely reaching it.
        assert!(!fresh_capital_cap_reached(0.012, 0.006, 3.0));
    }

    #[test]
    fn fresh_capital_cap_blocks_the_add_that_would_exceed_it() {
        // Already at 3x fresh capital; a 4th add would push to 4x.
        assert!(fresh_capital_cap_reached(0.018, 0.006, 3.0));
    }

    #[test]
    fn fresh_capital_cap_never_blocks_on_gains_alone() {
        // A position that grew 10x in value purely from price action has
        // fresh_capital_weth unchanged at the original entry size — the cap
        // must not trip just because the position is now "big".
        assert!(!fresh_capital_cap_reached(0.006, 0.006, 3.0));
    }

    // ---- V4 cold-sim authorization gate ------------------------------------

    #[test]
    fn v4_gate_authorizes_only_a_proven_round_trip() {
        use crate::execution::paper::Fill;

        let passed = V4GateResult {
            reason: V4_EXECUTION_UNSUPPORTED,
            learning_reason: V4_EXECUTION_UNSUPPORTED,
            fill: Some(Fill {
                tokens: 10.0,
                weth: 0.001,
                price_weth_per_token: 0.0001,
                haircut_bps: 120,
                ok: true,
                tx_hash: None,
                gas_weth: None,
            }),
            sim_duration_ms: 500,
            surface: None,
            family_hash: None,
            class: None,
        };
        assert!(passed.authorizes_live());

        let failed = V4GateResult {
            reason: V4_SIM_UNSELLABLE,
            learning_reason: V4_SIM_UNSELLABLE,
            fill: None,
            sim_duration_ms: 500,
            surface: None,
            family_hash: None,
            class: None,
        };
        assert!(!failed.authorizes_live());
        assert_eq!(failed.haircut_bps(), None);
    }

    /// #789-scale dust (~3e-11 tokens) must not become a gate fill, so the
    /// gate treats it as unsellable rather than authorizing live/paper open.
    #[test]
    fn v4_fill_from_sim_rejects_dust_below_min_fill_tokens() {
        use crate::execution::paper::MIN_FILL_TOKENS;
        use alloy::primitives::U256;

        // ~3.05e-11 whole tokens at 18 decimals — above zero, below the floor.
        let dust_base = U256::from(30_491_579u64);
        let sim = crate::venues::V4SimOutput {
            buy_ok: true,
            sell_ok: true,
            tokens_out: dust_base,
            native_back: U256::from(1u64),
            haircut_bps: 249,
            failure: None,
        };
        let tokens = dust_base.to_string().parse::<f64>().unwrap() / 1e18;
        assert!(tokens > 0.0 && tokens < MIN_FILL_TOKENS);
        assert!(v4_fill_from_sim(1_000_000_000_000_000, &sim).is_none());

        let refused = V4GateResult {
            reason: V4_SIM_UNSELLABLE,
            learning_reason: V4_SIM_UNSELLABLE,
            fill: None,
            sim_duration_ms: 500,
            surface: None,
            family_hash: None,
            class: None,
        };
        assert!(!refused.authorizes_live());
    }

    /// Fee-ceiling override keeps the fill for telemetry but rewrites reason,
    /// so `authorizes_live` must stay false.
    #[test]
    fn v4_gate_fee_reject_keeps_fill_but_does_not_authorize() {
        use crate::execution::paper::Fill;

        let fee_reject = V4GateResult {
            reason: "v4_fee_ceiling",
            learning_reason: "v4_fee_ceiling",
            fill: Some(Fill {
                tokens: 10.0,
                weth: 0.001,
                price_weth_per_token: 0.0001,
                haircut_bps: 120,
                ok: true,
                tx_hash: None,
                gas_weth: None,
            }),
            sim_duration_ms: 500,
            surface: None,
            family_hash: None,
            class: None,
        };
        assert!(fee_reject.fill.is_some());
        assert!(!fee_reject.authorizes_live());
    }

    // ---- V4 live dispatch (Task 9) ----------------------------------------

    #[test]
    fn v4_dispatch_paper_mode_refuses_production_paper() {
        assert_eq!(
            decide_v4_live_dispatch(ExecMode::Paper, true, true, true, V4_EXECUTION_UNSUPPORTED,),
            V4LiveDispatch::Refuse {
                reason: PRODUCTION_PAPER_DISABLED
            }
        );
    }

    #[test]
    fn v4_dispatch_confirm_requires_route_plan() {
        assert_eq!(
            decide_v4_live_dispatch(
                ExecMode::Confirm,
                true,
                false,
                true,
                V4_EXECUTION_UNSUPPORTED,
            ),
            V4LiveDispatch::Refuse {
                reason: V4_ROUTE_PLAN_REQUIRED
            }
        );
        assert_eq!(
            decide_v4_live_dispatch(
                ExecMode::Confirm,
                true,
                true,
                true,
                V4_EXECUTION_UNSUPPORTED,
            ),
            V4LiveDispatch::ProposeConfirm
        );
    }

    #[test]
    fn v4_dispatch_auto_eligible_enters_live() {
        assert_eq!(
            decide_v4_live_dispatch(ExecMode::Auto, true, true, true, V4_EXECUTION_UNSUPPORTED),
            V4LiveDispatch::EnterLive
        );
    }

    #[test]
    fn v4_observed_scale_in_targets_open_position_on_enter_or_confirm() {
        assert_eq!(
            v4_observed_scale_in_target(V4LiveDispatch::EnterLive, &[42, 99]),
            Some(42)
        );
        assert_eq!(
            v4_observed_scale_in_target(V4LiveDispatch::ProposeConfirm, &[7]),
            Some(7)
        );
        assert_eq!(
            v4_observed_scale_in_target(V4LiveDispatch::EnterLive, &[]),
            None
        );
        assert_eq!(
            v4_observed_scale_in_target(
                V4LiveDispatch::Refuse {
                    reason: PRODUCTION_PAPER_DISABLED
                },
                &[1]
            ),
            None
        );
    }

    #[test]
    fn v4_dispatch_auto_sim_failure_does_not_send() {
        assert_eq!(
            decide_v4_live_dispatch(ExecMode::Auto, false, true, true, V4_SIM_ERROR),
            V4LiveDispatch::Refuse {
                reason: V4_SIM_ERROR
            }
        );
        assert_eq!(
            decide_v4_live_dispatch(ExecMode::Auto, false, true, true, V4_SIM_UNSELLABLE),
            V4LiveDispatch::Refuse {
                reason: V4_SIM_UNSELLABLE
            }
        );
    }

    #[test]
    fn v4_dispatch_auto_without_wallet_named_refusal() {
        assert_eq!(
            decide_v4_live_dispatch(ExecMode::Auto, true, true, false, V4_EXECUTION_UNSUPPORTED),
            V4LiveDispatch::Refuse {
                reason: V4_LIVE_WALLET_MISSING
            }
        );
    }

    fn gate_leader(enabled: bool, size_weth: f64) -> crate::types::LeaderConfig {
        crate::types::LeaderConfig {
            address: "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6".into(),
            handle: "gatetest".into(),
            enabled,
            size_weth,
            mc_floor_weth: None,
            mc_ceiling_weth: None,
            min_buy_weth: 0.0,
            exit_mode: "mirror".into(),
            copy_gate_enabled: true,
            max_revm_price_gap_bps: 2_500,
            max_haircut_bps: 350,
            prevent_reentry: false,
            personal_tp_mult: 2.0,
            personal_tp_pct: 50,
            max_hold_secs: None,
            stop_loss_enabled: true,
            copy_role: "solo".into(),
        }
    }

    #[test]
    fn cluster_signal_role_is_not_solo_eligible() {
        let mut l = gate_leader(true, 0.1);
        l.copy_role = "cluster_signal".into();
        assert!(!l.is_solo_eligible());
        assert!(l.is_cluster_signal_eligible());
    }

    #[test]
    fn solo_role_is_not_cluster_signal_eligible() {
        let mut l = gate_leader(true, 0.1);
        l.copy_role = "solo".into();
        assert!(l.is_solo_eligible());
        assert!(!l.is_cluster_signal_eligible());
    }

    #[test]
    fn portfolio_gate_rejects_cluster_signal_role() {
        let mut observed = gate_leader(true, 0.01);
        observed.copy_role = "cluster_signal".into();
        assert_eq!(
            apply_portfolio_gate(
                exposure_entry::EntryDecision::Enter,
                Some(&observed),
                &observed,
                None,
            ),
            Some("leader_disabled")
        );
    }

    #[test]
    fn v2_portfolio_gate_precedence_is_exposure_then_leader_then_reentry() {
        let observed = gate_leader(true, 0.01);

        // All three failing at once: exposure wins, matching `handle_buy`.
        assert_eq!(
            apply_portfolio_gate(
                exposure_entry::EntryDecision::Skip("exposure: at max concurrent positions"),
                None,
                &observed,
                Some("reentry_blocked"),
            ),
            Some("exposure: at max concurrent positions")
        );

        // Exposure clear: leader-config outranks reentry.
        assert_eq!(
            apply_portfolio_gate(
                exposure_entry::EntryDecision::Enter,
                None,
                &observed,
                Some("reentry_blocked"),
            ),
            Some("leader_removed")
        );
        assert_eq!(
            apply_portfolio_gate(
                exposure_entry::EntryDecision::Enter,
                Some(&gate_leader(false, 0.01)),
                &observed,
                Some("reentry_blocked"),
            ),
            Some("leader_disabled")
        );
        // Still enabled, but the operator resized it since we observed the trade.
        assert_eq!(
            apply_portfolio_gate(
                exposure_entry::EntryDecision::Enter,
                Some(&gate_leader(true, 0.05)),
                &observed,
                None,
            ),
            Some("leader_config_changed")
        );

        // Only reentry failing.
        assert_eq!(
            apply_portfolio_gate(
                exposure_entry::EntryDecision::Enter,
                Some(&observed),
                &observed,
                Some("reentry_blocked"),
            ),
            Some("reentry_blocked")
        );

        // Nothing failing — the V2 entry proceeds.
        assert_eq!(
            apply_portfolio_gate(
                exposure_entry::EntryDecision::Enter,
                Some(&observed),
                &observed,
                None,
            ),
            None
        );
    }

    #[test]
    fn v2_entry_error_halts_only_on_unexplained_failures() {
        // Unexplained: we may have spent WETH with no managed position.
        for msg in [
            "broadcast timeout before send",
            "nonce too low",
            "eth_sendRawTransaction failed",
        ] {
            let (reason, halt) =
                classify_v2_entry_error(&PaperEnterError::SimFailed(msg.into()));
            assert_eq!(reason, V2_SEND_FAILED, "{msg}");
            assert!(halt, "{msg}");
        }
        for msg in [
            "receipt timeout after broadcast",
            "execution reverted: transfer failed",
            "v2 buy credited zero tokens (tx=0xabc)",
        ] {
            let (reason, halt) =
                classify_v2_entry_error(&PaperEnterError::SimFailed(msg.into()));
            assert_eq!(reason, V2_RECEIPT_FAILED, "{msg}");
            assert!(halt, "{msg}");
        }
        let (reason, halt) = classify_v2_entry_error(&PaperEnterError::NotSellable);
        assert_eq!(reason, V2_RECEIPT_FAILED);
        assert!(halt);
        let (reason, halt) =
            classify_v2_entry_error(&PaperEnterError::Store("position write failed".into()));
        assert_eq!(reason, V2_POSITION_PERSIST_FAILED);
        assert!(halt);

        // Explained refusals must not halt — re-halting on an already-known
        // condition would just latch V2 off for operator-visible reasons.
        let (reason, halt) = classify_v2_entry_error(&PaperEnterError::SimFailed(
            "v2_insufficient_weth_float: required=1 available=0".into(),
        ));
        assert_eq!(reason, "v2_insufficient_float");
        assert!(!halt);
        let (reason, halt) =
            classify_v2_entry_error(&PaperEnterError::SimFailed("v2_disabled".into()));
        assert_eq!(reason, V2_DISABLED);
        assert!(!halt);
        let (reason, halt) = classify_v2_entry_error(&PaperEnterError::SimFailed(
            "v2 route missing weth_is_token0".into(),
        ));
        assert_eq!(reason, "v2_entry_validation_failed");
        assert!(!halt);
        let (reason, halt) = classify_v2_entry_error(&PaperEnterError::Killed);
        assert_eq!(reason, "killed");
        assert!(!halt);
        let (reason, halt) = classify_v2_entry_error(&PaperEnterError::DuplicateOpenPosition);
        assert_eq!(reason, "duplicate_open_position");
        assert!(!halt);
        let (reason, halt) = classify_v2_entry_error(&PaperEnterError::BadAddress);
        assert_eq!(reason, "v2_entry_bad_address");
        assert!(!halt);
    }

    #[test]
    fn stale_nonce_refusal_does_not_latch_either_venue_off() {
        // Prod 2026-07-30: a local RadarSwapperV2 deploy from the same hot
        // wallet consumed nonce 1656; the core handed 1656 out again, the node
        // said "nonce too low: tx 1656 state 1657", and that single refusal
        // disabled copy_allow_v4 until an operator turned it back on. The
        // executor now resyncs and retries at a fresh nonce, and when even that
        // cannot reconcile it reports a tagged refusal: nothing was broadcast,
        // so skip the entry and leave the venue enabled.
        let tagged = PaperEnterError::SimFailed(
            "nonce_stale_refused: still stale after 3 fresh-nonce attempts: \
             nonce too low: address 0xb70b, tx: 1656 state: 1657"
                .into(),
        );

        let (reason, halt) = classify_v4_entry_error(&tagged);
        assert_eq!(reason, NONCE_STALE_REFUSED);
        assert!(!halt, "a nonce desync must not disable V4 entries");

        let (reason, halt) = classify_v2_entry_error(&tagged);
        assert_eq!(reason, NONCE_STALE_REFUSED);
        assert!(!halt, "a nonce desync must not disable V2 entries");
    }

    #[test]
    fn v4_entry_error_no_paper_fallback_and_halts_unexplained() {
        // Shared by watcher EnterLive and confirm-approve `copy_v4_live_enter`
        // Err (server::approve_entry → classify + halt → disable_new_v4_entries).
        // Task 10 fault matrix: unexplained send/receipt/persist → halt;
        // explained float/duplicate/kill/malformed-route → no halt.
        // (Integ file must not re-assert Display of constructed PaperEnterError.)

        // timeout before broadcast
        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::SimFailed(
            "broadcast timeout before send".into(),
        ));
        assert_eq!(reason, V4_SEND_FAILED);
        assert!(halt);

        // timeout after broadcast / receipt timeout / dropped receipt
        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::SimFailed(
            "receipt timeout after broadcast".into(),
        ));
        assert_eq!(reason, V4_RECEIPT_FAILED);
        assert!(halt);
        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::SimFailed(
            "dropped receipt: tx missing from mempool".into(),
        ));
        assert_eq!(reason, V4_RECEIPT_FAILED);
        assert!(halt);

        // A bare nonce conflict carries no proof that nothing was broadcast, so
        // it keeps the conservative send-failure treatment.
        let (reason, halt) =
            classify_v4_entry_error(&PaperEnterError::SimFailed("nonce too low".into()));
        assert_eq!(reason, V4_SEND_FAILED);
        assert!(halt);

        // crash / persist Store(_) after receipt before position write
        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::Store(
            "crash after receipt before position write".into(),
        ));
        assert_eq!(reason, V4_POSITION_PERSIST_FAILED);
        assert!(halt);

        // hook revert / zero credit
        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::SimFailed(
            "execution reverted: hook failed".into(),
        ));
        assert_eq!(reason, V4_RECEIPT_FAILED);
        assert!(halt);
        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::SimFailed(
            "v4 buy credited zero tokens (tx=0xabc)".into(),
        ));
        assert_eq!(reason, V4_RECEIPT_FAILED);
        assert!(halt);

        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::NotSellable);
        assert_eq!(reason, V4_RECEIPT_FAILED);
        assert!(halt);

        // Explained refusals must not engage the V4 entry halt.
        // low float (`v4_insufficient_native_float`) → halt false
        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::SimFailed(
            "v4_insufficient_native_float: required=1 available=0".into(),
        ));
        assert_eq!(reason, "v4_insufficient_float");
        assert!(!halt);
        // Already-halted / operator disabled — explain, do not re-halt
        let (reason, halt) =
            classify_v4_entry_error(&PaperEnterError::SimFailed("v4_disabled".into()));
        assert_eq!(reason, V4_DISABLED);
        assert!(!halt);
        let (_, halt) = classify_v4_entry_error(&PaperEnterError::Killed);
        assert!(!halt);
        let (_, halt) = classify_v4_entry_error(&PaperEnterError::DuplicateOpenPosition);
        assert!(!halt);
        let (_, halt) =
            classify_v4_entry_error(&PaperEnterError::ClawbackSuspected("leader sold".into()));
        assert!(!halt);
        // malformed persisted route
        let (reason, halt) = classify_v4_entry_error(&PaperEnterError::SimFailed(
            "route plan hash mismatch".into(),
        ));
        assert_eq!(reason, "v4_entry_validation_failed");
        assert!(!halt);
    }

    #[test]
    fn v4_dispatch_never_routes_eligible_to_paper_open() {
        // Structural invariant of the decision table: every authorizing
        // outcome is Refuse / EnterLive / ProposeConfirm — never a paper open.
        for mode in [ExecMode::Paper, ExecMode::Confirm, ExecMode::Auto] {
            for has_plan in [false, true] {
                for has_wallet in [false, true] {
                    let d = decide_v4_live_dispatch(
                        mode,
                        true,
                        has_plan,
                        has_wallet,
                        V4_EXECUTION_UNSUPPORTED,
                    );
                    match d {
                        V4LiveDispatch::Refuse { .. }
                        | V4LiveDispatch::EnterLive
                        | V4LiveDispatch::ProposeConfirm => {}
                    }
                }
            }
        }
    }

    #[test]
    fn a_gated_buy_revert_is_no_longer_reported_as_unsellable() {
        let hook: Address = "0xf295127365a2c3055fdfba01b0596da56dcfa444"
            .parse()
            .unwrap();
        let failure = crate::venues::sim::V4SimFailure {
            step: crate::venues::sim::V4SimStep::Buy,
            revert_data: Some(alloy::primitives::Bytes::from(vec![0x9e, 0x63, 0xf9, 0x91])),
            halt: None,
        };
        assert_eq!(
            v4_gate_reason_for_failure(&failure, hook),
            LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            "64 prod buys were mislabelled v4_sim_unsellable by this exact case"
        );
    }

    #[test]
    fn a_failed_sell_is_still_the_honeypot_reason() {
        let hook: Address = "0xf295127365a2c3055fdfba01b0596da56dcfa444"
            .parse()
            .unwrap();
        let failure = crate::venues::sim::V4SimFailure {
            step: crate::venues::sim::V4SimStep::Sell,
            revert_data: Some(alloy::primitives::Bytes::from(vec![0xde, 0xad, 0xbe, 0xef])),
            halt: None,
        };
        assert_eq!(
            v4_gate_reason_for_failure(&failure, hook),
            V4_SIM_UNSELLABLE
        );
    }

    #[test]
    fn sim_infrastructure_failures_are_sim_errors_not_unsellable() {
        let hook: Address = "0xf295127365a2c3055fdfba01b0596da56dcfa444"
            .parse()
            .unwrap();
        for step in [
            crate::venues::sim::V4SimStep::SwapperDeploy,
            crate::venues::sim::V4SimStep::FloatFund,
        ] {
            let failure = crate::venues::sim::V4SimFailure {
                step,
                revert_data: None,
                halt: Some("OutOfGas".into()),
            };
            assert_eq!(
                v4_gate_reason_for_failure(&failure, hook),
                V4_SIM_ERROR,
                "our own harness failing is not a statement about the token"
            );
        }
    }

    #[test]
    fn an_undecodable_hook_revert_is_gated_not_unsellable() {
        let hook: Address = "0xf295127365a2c3055fdfba01b0596da56dcfa444"
            .parse()
            .unwrap();
        let mut data = vec![0xaa, 0xbb, 0xcc, 0xdd];
        data.extend_from_slice(&[0u8; 12]);
        data.extend_from_slice(hook.as_slice());
        let failure = crate::venues::sim::V4SimFailure {
            step: crate::venues::sim::V4SimStep::Buy,
            revert_data: Some(alloy::primitives::Bytes::from(data)),
            halt: None,
        };
        assert_eq!(
            v4_gate_reason_for_failure(&failure, hook),
            LAUNCHPAD_HOOK_REJECTED
        );
    }

    #[test]
    fn gated_no_adapter_refuses_without_authorizing_live() {
        let refused = V4GateResult {
            reason: LAUNCHPAD_ADAPTER_MISSING,
            learning_reason: LAUNCHPAD_ADAPTER_MISSING,
            fill: None,
            sim_duration_ms: 0,
            surface: None,
            family_hash: None,
            class: Some(crate::venues::launchpad::registry::SurfaceClass::GatedNoAdapter),
        };
        assert!(
            !refused.authorizes_live(),
            "a gated buy with no adapter must never reach the generic live path"
        );
        assert_eq!(refused.haircut_bps(), None);
    }

    #[test]
    fn gated_with_adapter_fails_closed_like_no_adapter() {
        use crate::venues::launchpad::{GateState, SurfaceClass};
        // Inventory tag must NOT reopen the generic V4 sim (Critical 1).
        assert_eq!(
            refuse_known_gated(
                &SurfaceClass::GatedWithAdapter("rip_v1".into()),
                GateState::Confirmed
            ),
            Some(LAUNCHPAD_GATED_NOT_CALLABLE)
        );
        assert_eq!(
            refuse_known_gated(&SurfaceClass::GatedNoAdapter, GateState::Confirmed),
            Some(LAUNCHPAD_ADAPTER_MISSING)
        );
        assert_eq!(
            refuse_known_gated(&SurfaceClass::Unknown, GateState::Unknown),
            None,
            "unknown surfaces still probe"
        );
        assert_eq!(
            refuse_known_gated(&SurfaceClass::Generic, GateState::Ungated),
            None
        );

        let refused = V4GateResult {
            reason: LAUNCHPAD_GATED_NOT_CALLABLE,
            learning_reason: LAUNCHPAD_GATED_NOT_CALLABLE,
            fill: None,
            sim_duration_ms: 0,
            surface: None,
            family_hash: None,
            class: Some(SurfaceClass::GatedWithAdapter("rip_v1".into())),
        };
        assert!(
            !refused.authorizes_live(),
            "tagged gated family must never authorize live / reach RadarSwapperV4"
        );
        assert_eq!(
            gate_state_for_upsert(&refused),
            crate::venues::launchpad::GateState::Confirmed
        );
    }

    #[test]
    fn fingerprint_only_suspected_still_probes_via_cold_sim() {
        use crate::venues::launchpad::{GateState, SurfaceClass};

        // Fingerprint hit on an unknown family classifies gated, but must
        // not refuse — a false-positive byte match must still reach the
        // cold sim (global constraint: fingerprints classify, never refuse).
        let fingerprint_class = crate::venues::launchpad::classify_surface(
            &crate::venues::launchpad::fingerprint::CodeFingerprint {
                unlocker_codehash: None,
                hook_codehash: None,
                hook_contains_gate_selector: true,
            },
            false,
            GateState::Unknown,
            None,
        );
        assert_eq!(fingerprint_class, SurfaceClass::GatedNoAdapter);
        assert_eq!(
            refuse_known_gated(&fingerprint_class, GateState::Unknown),
            None,
            "fingerprint-only must fall through to simulate_v4_round_trip"
        );

        // Persisted Suspected (heuristic, not proof) likewise probes.
        assert_eq!(
            refuse_known_gated(&SurfaceClass::GatedNoAdapter, GateState::Suspected),
            None
        );
        assert_eq!(
            refuse_known_gated(
                &SurfaceClass::GatedWithAdapter("rip_v1".into()),
                GateState::Suspected
            ),
            None,
            "Suspected + inventory tag still probes; only Confirmed refuses"
        );
    }

    #[test]
    fn confirmed_gated_refuses_without_simulating() {
        use crate::venues::launchpad::{GateState, SurfaceClass};

        // Proven gate-shaped revert: fail closed before the ~584ms sim.
        assert_eq!(
            refuse_known_gated(&SurfaceClass::GatedNoAdapter, GateState::Confirmed),
            Some(LAUNCHPAD_ADAPTER_MISSING)
        );
        assert_eq!(
            refuse_known_gated(
                &SurfaceClass::GatedWithAdapter("rip_v1".into()),
                GateState::Confirmed
            ),
            Some(LAUNCHPAD_GATED_NOT_CALLABLE)
        );

        let refused = V4GateResult {
            reason: LAUNCHPAD_ADAPTER_MISSING,
            learning_reason: LAUNCHPAD_ADAPTER_MISSING,
            fill: None,
            sim_duration_ms: 0,
            surface: None,
            family_hash: None,
            class: Some(SurfaceClass::GatedNoAdapter),
        };
        assert_eq!(
            refused.sim_duration_ms, 0,
            "confirmed refuse path never ran a sim"
        );
        assert!(
            !refused.authorizes_live(),
            "confirmed gated must never reach a live send"
        );
    }

    #[test]
    fn probe_once_promotes_suspected_to_confirmed_fail_closed() {
        use crate::venues::launchpad::{FamilyClassCache, GateState, SurfaceClass};
        use alloy::primitives::B256;

        let cache = FamilyClassCache::default();
        let family = B256::repeat_byte(0x5a);

        // First buy: fingerprint/Suspected classifies gated but does not refuse.
        let fp = crate::venues::launchpad::fingerprint::CodeFingerprint {
            unlocker_codehash: None,
            hook_codehash: None,
            hook_contains_gate_selector: true,
        };
        let class =
            crate::venues::launchpad::classify_surface(&fp, false, GateState::Suspected, None);
        assert_eq!(class, SurfaceClass::GatedNoAdapter);
        assert_eq!(
            refuse_known_gated(&class, GateState::Suspected),
            None,
            "first sighting still probes"
        );

        // Probe returns selector-proven gate → in-process Confirmed promotion.
        cache.put(family, GateState::Suspected, None);
        let probe = V4GateResult {
            reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            learning_reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            fill: None,
            sim_duration_ms: 584,
            surface: None,
            family_hash: Some(family),
            class: Some(class),
        };
        remember_gate_from_probe(&cache, &probe);
        assert_eq!(
            cache.get(family),
            Some((GateState::Confirmed, None)),
            "ExternalBuysDisabled probe must promote family in-process"
        );

        // Second buy of the same family: Confirmed fails closed, no sim.
        let (known_gate, adapter) = cache.get(family).expect("promoted entry");
        let next_class =
            crate::venues::launchpad::classify_surface(&fp, false, known_gate, adapter);
        assert_eq!(next_class, SurfaceClass::GatedNoAdapter);
        assert_eq!(
            refuse_known_gated(&next_class, known_gate),
            Some(LAUNCHPAD_ADAPTER_MISSING),
            "subsequent buy must fail closed without another doomed sim"
        );
    }

    #[test]
    fn fee_reject_does_not_mask_launchpad_learning_or_alerts() {
        use crate::venues::launchpad::{FamilyClassCache, GateState, SurfaceClass};
        use alloy::primitives::B256;

        // Capital reason is fee ceiling; learning_reason stays gate-shaped.
        let v4 = V4GateResult {
            reason: "v4_fee_ceiling",
            learning_reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            fill: None,
            sim_duration_ms: 1,
            surface: None,
            family_hash: Some(B256::repeat_byte(0xab)),
            class: Some(SurfaceClass::Unknown),
        };
        assert!(
            v4.learning_reason.starts_with("launchpad_"),
            "is_missed / alert path keys off learning_reason"
        );
        assert_eq!(
            gate_state_for_upsert(&v4),
            GateState::Confirmed,
            "gate_state upsert must see the pre-fee_reject launchpad reason"
        );
        assert!(
            !v4.authorizes_live(),
            "capital path still honors fee_reject"
        );

        let cache = FamilyClassCache::default();
        cache.put(v4.family_hash.unwrap(), GateState::Unknown, None);
        remember_gate_from_probe(&cache, &v4);
        assert_eq!(
            cache.get(v4.family_hash.unwrap()),
            Some((GateState::Confirmed, None)),
            "probe promotion must use learning_reason, not fee_reject"
        );
    }

    #[test]
    fn external_buys_disabled_promotes_confirmed_next_buy_fails_closed() {
        use crate::venues::launchpad::{FamilyClassCache, GateState, SurfaceClass};
        use alloy::primitives::B256;

        let cache = FamilyClassCache::default();
        let family = B256::repeat_byte(0xc1);
        let fp = crate::venues::launchpad::fingerprint::CodeFingerprint {
            unlocker_codehash: None,
            hook_codehash: None,
            hook_contains_gate_selector: false,
        };
        cache.put(family, GateState::Unknown, None);

        let probe = V4GateResult {
            reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            learning_reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            fill: None,
            sim_duration_ms: 584,
            surface: None,
            family_hash: Some(family),
            class: Some(SurfaceClass::Unknown),
        };
        assert_eq!(
            gate_state_for_upsert(&probe),
            GateState::Confirmed,
            "DB upsert must persist Confirmed so a later process start refuses"
        );
        remember_gate_from_probe(&cache, &probe);

        let (known_gate, adapter) = cache.get(family).expect("promoted");
        assert_eq!(known_gate, GateState::Confirmed);
        let next = crate::venues::launchpad::classify_surface(&fp, false, known_gate, adapter);
        assert_eq!(next, SurfaceClass::GatedNoAdapter);
        assert_eq!(
            refuse_known_gated(&next, known_gate),
            Some(LAUNCHPAD_ADAPTER_MISSING),
            "selector-proven gate must fail closed without another sim"
        );
    }

    #[test]
    fn hook_rejected_stays_suspected_so_next_buy_still_probes() {
        use crate::venues::launchpad::{FamilyClassCache, GateState, SurfaceClass};
        use alloy::primitives::B256;

        let cache = FamilyClassCache::default();
        let family = B256::repeat_byte(0xc2);
        let fp = crate::venues::launchpad::fingerprint::CodeFingerprint {
            unlocker_codehash: None,
            hook_codehash: None,
            hook_contains_gate_selector: false,
        };
        cache.put(family, GateState::Unknown, None);

        let probe = V4GateResult {
            reason: LAUNCHPAD_HOOK_REJECTED,
            learning_reason: LAUNCHPAD_HOOK_REJECTED,
            fill: None,
            sim_duration_ms: 584,
            surface: None,
            family_hash: Some(family),
            class: Some(SurfaceClass::Unknown),
        };
        // Distinct classification retained for telemetry / operator alert.
        assert!(probe.learning_reason.starts_with("launchpad_"));
        assert_eq!(
            gate_state_for_upsert(&probe),
            GateState::Suspected,
            "HookRejected must not write confirmed to DB (would permanently refuse)"
        );
        remember_gate_from_probe(&cache, &probe);
        assert_eq!(
            cache.get(family),
            Some((GateState::Suspected, None)),
            "address heuristic must not promote to Confirmed in-process"
        );

        let (known_gate, adapter) = cache.get(family).expect("suspected entry");
        let next = crate::venues::launchpad::classify_surface(&fp, false, known_gate, adapter);
        assert_eq!(next, SurfaceClass::GatedNoAdapter);
        assert_eq!(
            refuse_known_gated(&next, known_gate),
            None,
            "after HookRejected the next buy must still reach simulate_v4_round_trip"
        );
    }

    #[test]
    fn hook_rejected_then_external_buys_disabled_promotes_to_confirmed() {
        use crate::venues::launchpad::{FamilyClassCache, GateState, SurfaceClass};
        use alloy::primitives::B256;

        let cache = FamilyClassCache::default();
        let family = B256::repeat_byte(0xc3);
        let fp = crate::venues::launchpad::fingerprint::CodeFingerprint {
            unlocker_codehash: None,
            hook_codehash: None,
            hook_contains_gate_selector: false,
        };

        // First probe: loose heuristic → Suspected, still probes.
        cache.put(family, GateState::Unknown, None);
        let hook_rej = V4GateResult {
            reason: LAUNCHPAD_HOOK_REJECTED,
            learning_reason: LAUNCHPAD_HOOK_REJECTED,
            fill: None,
            sim_duration_ms: 400,
            surface: None,
            family_hash: Some(family),
            class: Some(SurfaceClass::Unknown),
        };
        remember_gate_from_probe(&cache, &hook_rej);
        let (gate_after_heuristic, _) = cache.get(family).expect("after HookRejected");
        assert_eq!(gate_after_heuristic, GateState::Suspected);
        assert_eq!(
            refuse_known_gated(&SurfaceClass::GatedNoAdapter, gate_after_heuristic),
            None,
            "suspicion still probes so a later real gate selector can be observed"
        );

        // Later probe: real selector → Confirmed, subsequent buy fails closed.
        let proven = V4GateResult {
            reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            learning_reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            fill: None,
            sim_duration_ms: 400,
            surface: None,
            family_hash: Some(family),
            class: Some(SurfaceClass::Unknown),
        };
        remember_gate_from_probe(&cache, &proven);
        assert_eq!(gate_state_for_upsert(&proven), GateState::Confirmed);
        let (known_gate, adapter) = cache.get(family).expect("after ExternalBuysDisabled");
        assert_eq!(known_gate, GateState::Confirmed);
        let next = crate::venues::launchpad::classify_surface(&fp, false, known_gate, adapter);
        assert_eq!(
            refuse_known_gated(&next, known_gate),
            Some(LAUNCHPAD_ADAPTER_MISSING),
            "selector proof after HookRejected suspicion must promote to fail-closed"
        );
    }

    #[test]
    fn leader_trade_surface_columns_populate_from_observed_surface() {
        use crate::venues::launchpad::ExecutionSurface;
        use alloy::primitives::Address;

        let to: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let unlocker: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let surface = ExecutionSurface {
            chain_id: 8453,
            tx_to: Some(to),
            selector: Some([0xab, 0xcd, 0xef, 0x01]),
            unlocker: Some(unlocker),
            hooks: vec![],
            side: "buy",
        };
        let (tx_to, selector, unlocker_s, json) = leader_trade_surface_columns(Some(&surface));
        assert_eq!(
            tx_to.as_deref(),
            Some("0x1111111111111111111111111111111111111111")
        );
        assert_eq!(selector.as_deref(), Some("0xabcdef01"));
        assert_eq!(
            unlocker_s.as_deref(),
            Some("0x2222222222222222222222222222222222222222")
        );
        assert!(
            json.is_some(),
            "execution_surface_json must be set when surface is present"
        );
        let (a, b, c, d) = leader_trade_surface_columns(None);
        assert!(a.is_none() && b.is_none() && c.is_none() && d.is_none());
    }

    #[test]
    fn remember_gate_from_probe_promotes_only_on_selector_proof() {
        use crate::venues::launchpad::{FamilyClassCache, GateState, SurfaceClass};
        use alloy::primitives::B256;

        let cache = FamilyClassCache::default();
        let family = B256::repeat_byte(0x42);
        // First probe resolve would have cached Unknown.
        cache.put(family, GateState::Unknown, None);

        let v4 = V4GateResult {
            reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            learning_reason: LAUNCHPAD_EXTERNAL_BUYS_DISABLED,
            fill: None,
            sim_duration_ms: 1,
            surface: None,
            family_hash: Some(family),
            class: Some(SurfaceClass::Unknown),
        };
        remember_gate_from_probe(&cache, &v4);

        // Subsequent classify must fail closed — Confirmed + no adapter.
        assert_eq!(
            crate::venues::launchpad::classify_surface(
                &crate::venues::launchpad::fingerprint::CodeFingerprint {
                    unlocker_codehash: None,
                    hook_codehash: None,
                    hook_contains_gate_selector: false,
                },
                false,
                GateState::Confirmed,
                None,
            ),
            SurfaceClass::GatedNoAdapter
        );
        // And the cache itself must no longer be stuck on Unknown.
        assert_eq!(cache.get(family), Some((GateState::Confirmed, None)));
    }
}

#[cfg(test)]
mod feed_supervisor_tests {
    use super::supervise_feed_reconnect;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn supervisor_reconnects_after_feed_exit() {
        // Mock: feed function that exits immediately N times, then blocks.
        let call_count = Arc::new(AtomicU32::new(0));
        let cc = call_count.clone();

        let supervisor = tokio::spawn(async move {
            supervise_feed_reconnect(
                || {
                    let cc = cc.clone();
                    async move {
                        let n = cc.fetch_add(1, Ordering::SeqCst) + 1;
                        if n < 4 {
                            Err(anyhow::anyhow!("mock disconnect"))
                        } else {
                            std::future::pending::<()>().await;
                            Ok(())
                        }
                    }
                },
                || false,
                Duration::from_millis(1),
                Duration::from_millis(5),
                Duration::from_secs(60),
            )
            .await;
        });

        // After 3 rapid exits, the supervisor should have reconnected 3 times
        // (verified by call_count reaching 3+)
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if call_count.load(Ordering::SeqCst) >= 3 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("supervisor should reconnect at least 3 times within 5s");

        assert!(call_count.load(Ordering::SeqCst) >= 3);
        supervisor.abort();
    }

    #[tokio::test]
    async fn supervisor_stops_on_clean_ok() {
        let call_count = Arc::new(AtomicU32::new(0));
        let cc = call_count.clone();

        supervise_feed_reconnect(
            || {
                let cc = cc.clone();
                async move {
                    cc.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            || false,
            Duration::from_millis(1),
            Duration::from_millis(5),
            Duration::from_secs(60),
        )
        .await;

        assert_eq!(
            call_count.load(Ordering::SeqCst),
            1,
            "Ok(()) must stop the supervisor without another attempt"
        );
    }

    #[tokio::test]
    async fn supervisor_stops_when_sender_closed() {
        let call_count = Arc::new(AtomicU32::new(0));
        let cc = call_count.clone();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed_flag = closed.clone();

        supervise_feed_reconnect(
            || {
                let cc = cc.clone();
                let closed = closed.clone();
                async move {
                    cc.fetch_add(1, Ordering::SeqCst);
                    closed.store(true, Ordering::SeqCst);
                    Err(anyhow::anyhow!("mock disconnect"))
                }
            },
            || closed_flag.load(Ordering::SeqCst),
            Duration::from_millis(1),
            Duration::from_millis(5),
            Duration::from_secs(60),
        )
        .await;

        assert_eq!(
            call_count.load(Ordering::SeqCst),
            1,
            "is_closed after Err must prevent reconnect"
        );
    }

    #[tokio::test]
    async fn supervisor_resets_backoff_after_healthy_session() {
        let call_count = Arc::new(AtomicU32::new(0));
        let cc = call_count.clone();
        let healthy_run = Duration::from_millis(30);

        let supervisor = tokio::spawn(async move {
            supervise_feed_reconnect(
                || {
                    let cc = cc.clone();
                    async move {
                        let n = cc.fetch_add(1, Ordering::SeqCst) + 1;
                        match n {
                            // Escalate backoff: 50 → 100 → 200 → 400 (cap).
                            1 | 2 | 3 => Err(anyhow::anyhow!("crash loop")),
                            // Healthy session long enough to reset backoff to 50ms.
                            4 => {
                                tokio::time::sleep(Duration::from_millis(40)).await;
                                Err(anyhow::anyhow!("drop after healthy"))
                            }
                            _ => {
                                std::future::pending::<()>().await;
                                Ok(())
                            }
                        }
                    }
                },
                || false,
                Duration::from_millis(50),
                Duration::from_millis(400),
                healthy_run,
            )
            .await;
        });

        // Timeline with reset: 50+100+200 + 40 healthy + 50 ≈ 440ms → attempt 5.
        // Without reset the post-healthy sleep stays at 400ms → ~790ms.
        tokio::time::timeout(Duration::from_millis(600), async {
            loop {
                if call_count.load(Ordering::SeqCst) >= 5 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("healthy session must reset backoff so the next attempt starts quickly");

        supervisor.abort();
    }
}

#[cfg(test)]
mod fast_path_tests {
    use super::*;
    use crate::copytrade::feed_decode;
    use alloy::primitives::{Address, B256};
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    use std::sync::Arc;

    fn control_with_flags(fast_path: bool, solo: bool) -> Arc<ControlState> {
        let c = ControlState::new(ExecMode::Auto, false);
        c.set_copy_fast_path_for_test(fast_path);
        c.set_copy_solo_enabled_for_test(solo);
        c
    }

    #[tokio::test]
    async fn fast_path_broadcasts_without_receipt_when_enabled() {
        // Setup: control.copy_fast_path = true, control.copy_solo_enabled = true
        // Feed delivers FeedTx with known router calldata
        // Assert: entry was attempted (mock executor called)
        //         ws_to_broadcast_ms is set
        //         fetch_receipt_aggressive was NOT called on the hot path
        let control = control_with_flags(true, true);
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        let receipt_called = Arc::new(AtomicBool::new(false));
        let entry_attempted = Arc::new(AtomicBool::new(false));
        let broadcast_ms = Arc::new(AtomicI64::new(-1));

        let rc = receipt_called.clone();
        let ea = entry_attempted.clone();
        let bm = broadcast_ms.clone();
        let arrival_ms = now_unix_ms().saturating_sub(5);

        let stamped = run_feed_tx_after_dedup(
            &control,
            Some(feed_decode::KNOWN_ROUTER),
            input,
            arrival_ms,
            || {
                rc.store(true, Ordering::SeqCst);
            },
            |decoded, ws_to_broadcast_ms| {
                assert_eq!(
                    decoded.token,
                    alloy::primitives::address!("d2259fcb0408417ab93a637e1ea357c6ffb7d786")
                );
                ea.store(true, Ordering::SeqCst);
                bm.store(ws_to_broadcast_ms, Ordering::SeqCst);
                ws_to_broadcast_ms
            },
        )
        .await;

        assert!(
            entry_attempted.load(Ordering::SeqCst),
            "fast path must attempt entry"
        );
        assert!(
            !receipt_called.load(Ordering::SeqCst),
            "fetch_receipt must not run on the hot path"
        );
        let ms = stamped.expect("ws_to_broadcast_ms must be set");
        assert!(ms >= 0);
        assert_eq!(broadcast_ms.load(Ordering::SeqCst), ms);
    }

    #[tokio::test]
    async fn fast_path_disabled_falls_through_to_receipt() {
        // Setup: control.copy_fast_path = false
        // Feed delivers same FeedTx
        // Assert: fetch_receipt_aggressive IS called (existing path)
        let control = control_with_flags(false, true);
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        let receipt_called = Arc::new(AtomicBool::new(false));
        let entry_attempted = Arc::new(AtomicBool::new(false));

        let rc = receipt_called.clone();
        let ea = entry_attempted.clone();

        let stamped = run_feed_tx_after_dedup(
            &control,
            Some(feed_decode::KNOWN_ROUTER),
            input,
            now_unix_ms(),
            || {
                rc.store(true, Ordering::SeqCst);
            },
            |_decoded, ms| {
                ea.store(true, Ordering::SeqCst);
                ms
            },
        )
        .await;

        assert!(
            receipt_called.load(Ordering::SeqCst),
            "receipt path must run when fast path is off"
        );
        assert!(!entry_attempted.load(Ordering::SeqCst));
        assert!(stamped.is_none());
    }

    #[tokio::test]
    async fn unknown_selector_falls_through_to_receipt() {
        // Setup: control.copy_fast_path = true
        // Feed delivers FeedTx with unknown router
        // Assert: falls through to receipt path
        let control = control_with_flags(true, true);
        let mut input = include_bytes!("testdata/swap_calldata_yoda_913.bin").to_vec();
        input[0..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let receipt_called = Arc::new(AtomicBool::new(false));
        let entry_attempted = Arc::new(AtomicBool::new(false));

        let rc = receipt_called.clone();
        let ea = entry_attempted.clone();

        let stamped = run_feed_tx_after_dedup(
            &control,
            Some(feed_decode::KNOWN_ROUTER),
            &input,
            now_unix_ms(),
            || {
                rc.store(true, Ordering::SeqCst);
            },
            |_decoded, ms| {
                ea.store(true, Ordering::SeqCst);
                ms
            },
        )
        .await;

        assert!(
            receipt_called.load(Ordering::SeqCst),
            "unknown selector must fall through to receipt"
        );
        assert!(!entry_attempted.load(Ordering::SeqCst));
        assert!(stamped.is_none());
    }

    #[test]
    fn route_plan_from_decoded_swap_builds_verified_v4_hop() {
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        let decoded = feed_decode::try_decode_swap(Some(feed_decode::KNOWN_ROUTER), input)
            .expect("fixture must decode");
        let record = route_plan_from_decoded_swap(&decoded, 54_054_054, B256::ZERO)
            .expect("decoded native swap must build a route plan");
        assert_eq!(record.plan.hop_count(), 1);
        assert!(record.plan.input_currency().is_zero());
        assert_eq!(record.plan.output_token(), decoded.token);
        record.plan.verify().expect("pool id must match implied key");
    }

    #[test]
    fn solo_disabled_skips_fast_path_even_when_flag_on() {
        let control = control_with_flags(true, false);
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        assert!(
            try_feed_fast_path_decode(&control, Some(feed_decode::KNOWN_ROUTER), input).is_none()
        );
    }

    #[test]
    fn killed_control_still_classifies_fast_path_for_gate_layer() {
        // Path choice is toggle+decode only; kill is applied in buy gates.
        let control = ControlState::new(ExecMode::Auto, true);
        control.set_copy_fast_path_for_test(true);
        control.set_copy_solo_enabled_for_test(true);
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        assert!(
            try_feed_fast_path_decode(&control, Some(feed_decode::KNOWN_ROUTER), input).is_some()
        );
        assert!(!control.entries_allowed());
    }

    #[test]
    fn solo_off_auto_refuses_receipt_solo_enter() {
        // Critical regression: Solo OFF must refuse solo live enter even in Auto;
        // kill stays on entries_allowed (still true here).
        let control = ControlState::new(ExecMode::Auto, false);
        control.set_copy_solo_enabled_for_test(false);
        control.set_copy_fast_path_for_test(true);
        assert!(
            control.entries_allowed(),
            "kill switch must remain independent of solo toggle"
        );
        assert!(
            !solo_live_enter_allowed(&control),
            "Solo OFF must refuse feed/Alchemy/receipt solo enters"
        );
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        assert!(
            try_feed_fast_path_decode(&control, Some(feed_decode::KNOWN_ROUTER), input).is_none(),
            "fast-path decode stays gated when Solo OFF"
        );
    }

    #[test]
    fn solo_on_auto_allows_solo_enter() {
        let control = control_with_flags(true, true);
        assert!(solo_live_enter_allowed(&control));
        assert!(control.entries_allowed());
    }

    #[test]
    fn fast_path_worker_limit_aborts_dedup_not_complete() {
        let mut d = TxDedup::new();
        let h = B256::repeat_byte(0x71);
        assert!(d.try_begin(h));
        // Simulate buy-worker limit: abort (not complete) so Alchemy may retry.
        d.abort(h);
        assert!(
            d.try_begin(h),
            "worker-limit abort must leave hash retryable"
        );
        d.complete(h);
        assert!(!d.try_begin(h), "complete after send keeps hash suppressed");
    }

    #[test]
    fn classify_matches_decode_outcome() {
        let on = control_with_flags(true, true);
        let off = control_with_flags(false, true);
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        assert_eq!(
            classify_feed_tx_hot_path(&on, Some(feed_decode::KNOWN_ROUTER), input),
            FeedTxHotPath::FastPath
        );
        assert_eq!(
            classify_feed_tx_hot_path(&off, Some(feed_decode::KNOWN_ROUTER), input),
            FeedTxHotPath::ReceiptFallback
        );
        assert_eq!(
            classify_feed_tx_hot_path(&on, Some(Address::repeat_byte(0xAB)), input),
            FeedTxHotPath::ReceiptFallback
        );
    }
}

#[cfg(test)]
mod cluster_route_tests {
    use super::*;
    use crate::copytrade::cluster::{self, ClusterDecision, ClusterState, SkipReason, YODA, NEO};
    use crate::copytrade::feed_decode;
    use alloy::primitives::{Address, B256};
    use std::sync::Arc;

    fn control_cluster(cluster: bool, solo: bool) -> Arc<ControlState> {
        let c = ControlState::new(ExecMode::Auto, false);
        c.set_copy_cluster_enabled_for_test(cluster);
        c.set_copy_solo_enabled_for_test(solo);
        c.set_copy_fast_path_for_test(true);
        c
    }

    fn yoda_decoded() -> feed_decode::DecodedSwap {
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        feed_decode::try_decode_swap(Some(feed_decode::KNOWN_ROUTER), input)
            .expect("fixture must decode")
    }

    #[tokio::test]
    async fn cluster_wallet_tx_routes_to_cluster_first() {
        // Setup: Yoda is a cluster signal wallet, copy_cluster_enabled = true
        // Feed delivers FeedTx from Yoda with decodable calldata
        // Assert: cluster path calls try_begin first
        //         cluster_events row inserted
        //         solo-copy path does NOT double-enter
        let control = control_cluster(true, true);
        let mut dedup = TxDedup::new();
        let mut cluster = ClusterState::new(cluster::default_config());
        let decoded = yoda_decoded();
        let tx_hash = B256::repeat_byte(0x42);
        let size_eth = wei_to_ether(u128::try_from(decoded.amount_in_wei).unwrap_or(u128::MAX));

        let route = route_cluster_feed_signal(
            YODA,
            tx_hash,
            &control,
            &mut dedup,
            &mut cluster,
            Some(&decoded),
            size_eth,
            "v4",
            1_000,
            false,
            None,
            true,
        );

        assert!(
            matches!(route.decision, Some(ClusterDecision::Scout { .. })),
            "Yoda first buy must scout"
        );
        assert_eq!(route.event_type, "scout_entered");
        assert!(route.skip_reason.is_none());
        assert!(!route.solo_may_claim, "solo must not double-enter after scout");
        assert!(
            !dedup.try_begin(tx_hash),
            "in-flight cluster claim must block solo try_begin until enter completes or aborts"
        );
        assert!(cluster.has_window(decoded.token));
    }

    #[test]
    fn failure_after_cluster_claim_aborts_dedup_allows_solo() {
        let control = control_cluster(true, true);
        let mut dedup = TxDedup::new();
        let mut cluster = ClusterState::new(cluster::default_config());
        let decoded = yoda_decoded();
        let tx_hash = B256::repeat_byte(0x47);
        let size_eth = wei_to_ether(u128::try_from(decoded.amount_in_wei).unwrap_or(u128::MAX));

        let route = route_cluster_feed_signal(
            YODA,
            tx_hash,
            &control,
            &mut dedup,
            &mut cluster,
            Some(&decoded),
            size_eth,
            "v4",
            1_000,
            false,
            None,
            true,
        );
        assert!(matches!(route.decision, Some(ClusterDecision::Scout { .. })));
        assert!(!dedup.try_begin(tx_hash), "held in-flight after scout claim");
        assert!(cluster.has_window(decoded.token));

        // Simulate enter failure: abort + forget (abort_cluster_claim).
        dedup.abort(tx_hash);
        cluster.forget_entry(YODA, decoded.token);

        assert!(
            dedup.try_begin(tx_hash),
            "abort after enter failure must free hash for solo"
        );
        assert!(
            !cluster.has_window(decoded.token),
            "forget_entry must roll back tentative scout window"
        );
    }

    #[test]
    fn confirm_without_open_position_skips() {
        assert_eq!(
            cluster_confirm_open_position_id(&[]),
            Err(SkipReason::ScoutNotConfirmed.as_str())
        );
        assert_eq!(cluster_confirm_open_position_id(&[42]), Ok(42));
    }

    #[test]
    fn confirm_no_position_preserves_scout_window() {
        // Confirm raced scout inclusion: abort dedup + skip, but do not forget
        // the scout window (forget_entry on Neo must leave Yoda's entry).
        let mut cluster = ClusterState::new(cluster::default_config());
        let decoded = yoda_decoded();
        let control = control_cluster(true, true);
        let _ = cluster.on_signal(
            YODA,
            decoded.token,
            0.08,
            "v4",
            1_000,
            Some(decoded.clone()),
            &control,
            false,
        );
        let _ = cluster.on_signal(
            NEO,
            decoded.token,
            0.1,
            "v4",
            2_000,
            Some(decoded.clone()),
            &control,
            false,
        );
        assert!(cluster.has_window(decoded.token));
        // Simulate ScoutNotConfirmed path: forget only if we called forget_entry(NEO)
        // incorrectly wiping both — Neo removal must leave Yoda.
        cluster.forget_entry(NEO, decoded.token);
        assert!(
            cluster.has_window(decoded.token),
            "scout window must survive confirm_no_position without forgetting Yoda"
        );
    }

    #[test]
    fn dedup_busy_cluster_signal_emits_skip_row() {
        let control = control_cluster(true, true);
        let mut dedup = TxDedup::new();
        let mut cluster = ClusterState::new(cluster::default_config());
        let decoded = yoda_decoded();
        let tx_hash = B256::repeat_byte(0x48);
        let size_eth = wei_to_ether(u128::try_from(decoded.amount_in_wei).unwrap_or(u128::MAX));

        assert!(dedup.try_begin(tx_hash), "pre-claim as if another path holds hash");
        let route = route_cluster_feed_signal(
            YODA,
            tx_hash,
            &control,
            &mut dedup,
            &mut cluster,
            Some(&decoded),
            size_eth,
            "v4",
            1_000,
            false,
            None,
            true,
        );

        assert_eq!(route.event_type, "skip");
        assert_eq!(
            route.skip_reason.as_deref(),
            Some(SkipReason::DedupBusy.as_str())
        );
        assert!(!route.solo_may_claim);
        assert_eq!(route.token, decoded.token);
    }

    #[test]
    fn cluster_exposure_limit_blocks_scout() {
        let snapshot = exposure_entry::ExposureSnapshot {
            open_count: 10,
            total_at_risk_weth: 0.0,
            token_at_risk_weth: 0.0,
            realized_pnl_window_weth: 0.0,
        };
        let limits = ExposureLimits {
            max_concurrent: 3,
            max_total_at_risk_weth: 10.0,
            per_token_max_weth: 5.0,
            daily_loss_breaker_weth: 100.0,
        };
        assert!(matches!(
            cluster_exposure_decision(0.05, false, false, &snapshot, &limits),
            exposure_entry::EntryDecision::Skip(_)
        ));
        // Confirm / scale-in drops concurrency cap.
        assert!(matches!(
            cluster_exposure_decision(0.05, true, true, &snapshot, &limits),
            exposure_entry::EntryDecision::Enter
        ));
    }

    #[test]
    fn cluster_skip_aborts_dedup_so_solo_can_claim() {
        let control = control_cluster(true, true);
        let mut dedup = TxDedup::new();
        let mut cluster = ClusterState::new(cluster::default_config());
        let decoded = yoda_decoded();
        let tx_hash = B256::repeat_byte(0x43);

        let route = route_cluster_feed_signal(
            NEO,
            tx_hash,
            &control,
            &mut dedup,
            &mut cluster,
            Some(&decoded),
            0.001, // below NEO min
            "v4",
            1_000,
            false,
            None,
            true,
        );

        assert_eq!(route.event_type, "skip");
        assert_eq!(route.skip_reason.as_deref(), Some(SkipReason::BelowMinSize.as_str()));
        assert!(route.solo_may_claim);
        assert!(
            dedup.try_begin(tx_hash),
            "abort must free the hash for solo-copy"
        );
    }

    #[test]
    fn cluster_disabled_observation_does_not_claim_dedup() {
        let control = control_cluster(false, true);
        let mut dedup = TxDedup::new();
        let mut cluster = ClusterState::new(cluster::default_config());
        let decoded = yoda_decoded();
        let tx_hash = B256::repeat_byte(0x44);

        let route = route_cluster_feed_signal(
            YODA,
            tx_hash,
            &control,
            &mut dedup,
            &mut cluster,
            Some(&decoded),
            0.08,
            "v4",
            1_000,
            false,
            None,
            true,
        );

        assert_eq!(route.event_type, "trigger");
        assert!(route.skip_reason.is_none());
        assert!(route.solo_may_claim);
        assert!(
            dedup.try_begin(tx_hash),
            "observation must leave dedup free for solo"
        );
    }

    #[test]
    fn decode_miss_skips_and_allows_solo() {
        let control = control_cluster(true, true);
        let mut dedup = TxDedup::new();
        let mut cluster = ClusterState::new(cluster::default_config());
        let tx_hash = B256::repeat_byte(0x45);

        let route = route_cluster_feed_signal(
            YODA,
            tx_hash,
            &control,
            &mut dedup,
            &mut cluster,
            None,
            0.0,
            "unknown",
            1_000,
            false,
            Some(SkipReason::UnknownSelector),
            true,
        );

        assert_eq!(route.event_type, "skip");
        assert_eq!(
            route.skip_reason.as_deref(),
            Some(SkipReason::UnknownSelector.as_str())
        );
        assert!(route.solo_may_claim);
        assert!(dedup.try_begin(tx_hash));
    }

    #[test]
    fn non_cluster_wallet_falls_through_to_solo() {
        let control = control_cluster(true, true);
        let mut dedup = TxDedup::new();
        let mut cluster = ClusterState::new(cluster::default_config());
        let tx_hash = B256::repeat_byte(0x46);
        let other = Address::repeat_byte(0xAB);

        let route = route_cluster_feed_signal(
            other,
            tx_hash,
            &control,
            &mut dedup,
            &mut cluster,
            None,
            0.0,
            "unknown",
            1_000,
            false,
            None,
            true,
        );

        assert_eq!(route.event_type, "");
        assert!(route.solo_may_claim);
        assert!(route.decision.is_none());
        assert!(dedup.try_begin(tx_hash));
    }

    #[test]
    fn wrong_copy_role_skips_without_on_signal_or_dedup_claim() {
        let control = control_cluster(true, true);
        let mut dedup = TxDedup::new();
        let mut cluster = ClusterState::new(cluster::default_config());
        let decoded = yoda_decoded();
        let tx_hash = B256::repeat_byte(0x49);
        let size_eth = wei_to_ether(u128::try_from(decoded.amount_in_wei).unwrap_or(u128::MAX));

        let route = route_cluster_feed_signal(
            YODA,
            tx_hash,
            &control,
            &mut dedup,
            &mut cluster,
            Some(&decoded),
            size_eth,
            "v4",
            1_000,
            false,
            None,
            false, // solo / non-eligible role
        );

        assert_eq!(route.event_type, "skip");
        assert_eq!(
            route.skip_reason.as_deref(),
            Some(SkipReason::WrongCopyRole.as_str())
        );
        assert!(route.solo_may_claim, "solo may still claim when role is solo");
        assert!(
            dedup.try_begin(tx_hash),
            "wrong role must not claim TxDedup"
        );
        assert!(
            !cluster.has_window(decoded.token),
            "must not call on_signal / open a window"
        );
    }

    #[test]
    fn wrong_copy_role_as_str_is_snake_case() {
        assert_eq!(SkipReason::WrongCopyRole.as_str(), "wrong_copy_role");
    }
}
