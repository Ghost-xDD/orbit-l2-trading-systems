//! Receipt-derived route extraction — turns the transaction receipt the
//! watcher already fetched for classification into a [`RouteDescriptor`],
//! with zero additional discovery RPCs for the common case.
//!
//! Every venue this module recognizes settles the target token to the
//! trader's wallet via a plain ERC-20 `Transfer` whose `from` is the
//! pool/singleton contract that just swapped — V2 pairs and V3 pools swap
//! and transfer from themselves; V4's `PoolManager` (a fixed, configured
//! singleton) settles via `take`, which still ends in a `Transfer` from the
//! `PoolManager` address itself when the recipient asks for the ERC-20
//! rather than leaving it as internal `PoolManager` credit. So: find the
//! Transfer that moved the target token to (buy) or from (sell) the leader,
//! then classify its counterparty address by which swap-event topic0
//! appears elsewhere in the same receipt for that address.

use super::descriptor::{ResolveSource, RouteConfidence, RouteDescriptor, VenueKind};
use alloy::primitives::{b256, Address, B256, U256};
use alloy::rpc::types::{Log, TransactionReceipt};

pub(crate) const TRANSFER_TOPIC0: B256 =
    b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

/// keccak256("Swap(address,uint256,uint256,uint256,uint256,address)") —
/// Uniswap V2 (and every standard V2-fork) pair `Swap` event. Well-known
/// constant, stable across chains since it's part of the canonical V2 core
/// contract that this chain's V2-shaped pools are forked from.
pub(crate) const V2_SWAP_TOPIC0: B256 =
    b256!("d78ad95fa46c994b6551d0da85fc275fe613ce37657fb8d5e3d130840159d822");

/// keccak256("Swap(address,address,int256,int256,uint160,uint128,int24)") —
/// Uniswap V3 pool `Swap` event. Re-declared from `chain::swaps::SWAP_TOPIC0`
/// (same value) so this module has no dependency on `chain`.
pub(crate) const V3_SWAP_TOPIC0: B256 =
    b256!("c42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67");

/// keccak256("Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24)")
/// — Uniswap V4 `IPoolManager.Swap`, per the public V4-core event signature
/// (`IPoolManager.sol`). Computed offline (see `examples/topic_test.rs` in
/// this crate's history) — NOT yet confirmed against a live Robinhood Chain
/// transaction (no V4 tx has been captured in a fixture yet), so routes
/// matched against this topic are recorded at [`RouteConfidence::Observed`],
/// never higher, until a real receipt confirms it.
pub const V4_SWAP_TOPIC0: B256 =
    b256!("40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f");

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

/// True if `log` is a recognized swap-style event from any venue this
/// module knows about (V2 pair, V3 pool, or V4 `PoolManager`). Used by
/// `copytrade::watcher::classify_leader_tx` to require real swap evidence
/// for the native-ETH-funded buy fallback, in addition to its own
/// V3-specific check — a native ETH transfer alone (e.g. into a claim/vault
/// contract) is not proof a swap happened.
pub fn is_recognized_swap_log(log: &Log) -> bool {
    matches!(
        log.topics().first(),
        Some(t) if *t == V2_SWAP_TOPIC0 || *t == V3_SWAP_TOPIC0 || *t == V4_SWAP_TOPIC0
    )
}

/// Which venue emitted a swap-style event at `addr`, if any, based on other
/// logs in the same receipt.
fn venue_for_address(receipt: &TransactionReceipt, addr: Address) -> Option<VenueKind> {
    for log in receipt.inner.logs() {
        if log.inner.address != addr {
            continue;
        }
        match log.topics().first() {
            Some(t) if *t == V3_SWAP_TOPIC0 => return Some(VenueKind::V3),
            Some(t) if *t == V2_SWAP_TOPIC0 => return Some(VenueKind::V2),
            _ => {}
        }
    }
    None
}

/// Sign-extends a 32-byte ABI word holding a signed integer. V4 encodes the
/// `Swap` event's `int128` amounts as full sign-extended 32-byte words, so
/// reading only the low 16 bytes yields nonsense for negative values.
pub(crate) fn signed_word(word: &[u8]) -> Option<i128> {
    let word: &[u8; 32] = word.try_into().ok()?;
    let negative = word[0] & 0x80 != 0;
    // A genuine sign-extended int128 has its upper 16 bytes entirely padding.
    // Anything else is a wider type or a corrupt log: refuse it rather than
    // truncate into a plausible-looking but wrong trade size.
    let padding = if negative { 0xff } else { 0x00 };
    if word[..16].iter().any(|b| *b != padding) {
        return None;
    }
    let low = u128::from_be_bytes(word[16..].try_into().ok()?);
    if negative {
        Some(low as i128) // the low 16 bytes are already two's complement
    } else {
        i128::try_from(low).ok()
    }
}

/// Net swapper-side deltas summed across every `PoolManager.Swap` log in the
/// receipt, as `(currency0, currency1)`. `None` when the receipt has no
/// `PoolManager` swap at all, or when any such log is malformed.
///
/// V4 emits the *swapper's* `BalanceDelta`, so a negative amount is what the
/// swapper paid and a positive amount is what it received. Summing over every
/// log rather than taking the first is deliberate: hook-fee skims appear as an
/// extra `Swap` in the opposite direction on the same pool, and only the sum
/// equals what the wallet actually paid and received. Confirmed 2026-07-27
/// against RIP buy `0xeba2…8d25a`, where the two logs
/// (`-0.0085 ETH / +233,771.93` and `+0.000085 ETH / -2,337.72`) sum to
/// exactly the wallet's `0.008415 ETH` cost and `231,434.21` token credit.
///
/// Only logs emitted by `pool_manager` itself count — the topic0 alone is not
/// proof of a real V4 swap (any contract can emit a colliding topic).
pub fn v4_swap_net_deltas(
    receipt: &TransactionReceipt,
    pool_manager: Address,
) -> Option<(i128, i128)> {
    let mut seen = false;
    let (mut net0, mut net1): (i128, i128) = (0, 0);
    for log in receipt.inner.logs() {
        if log.topics().first() != Some(&V4_SWAP_TOPIC0) || log.inner.address != pool_manager {
            continue;
        }
        let data = log.data().data.as_ref();
        if data.len() < 64 {
            return None;
        }
        let a0 = signed_word(&data[..32])?;
        let a1 = signed_word(&data[32..64])?;
        net0 = net0.checked_add(a0)?;
        net1 = net1.checked_add(a1)?;
        seen = true;
    }
    seen.then_some((net0, net1))
}

/// One V4 pool that swapped somewhere in the receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V4SwapCandidate {
    pub pool_id: B256,
    /// The emitting log's own address, so the caller can tell a real
    /// `PoolManager.Swap` apart from a topic0 collision at some unrelated
    /// contract (see `resolve`'s confidence promotion).
    pub emitter: Address,
}

/// Every distinct V4 pool that swapped in this receipt, in log order.
///
/// V4 has no per-pool contract address to match against a Transfer
/// counterparty (see the module doc comment), so unlike V2/V3 there is no
/// receipt-local way to tell *which* of these pools trades the token being
/// copied — a `PoolManager.Swap` log carries only a `PoolId`, and mapping
/// that to its currencies needs the `PoolKey`, which lives outside the
/// receipt. So this returns candidates rather than a decision, and the
/// caller (which has registry/RPC access to resolve keys) selects. Returning
/// only the first match is exactly the bug behind `docs/BUGS.md` #10.
pub fn v4_swap_candidates(receipt: &TransactionReceipt) -> Vec<V4SwapCandidate> {
    let mut out: Vec<V4SwapCandidate> = Vec::new();
    for log in receipt.inner.logs() {
        if log.topics().first() != Some(&V4_SWAP_TOPIC0) {
            continue;
        }
        // topics[1] is the indexed PoolId when present.
        let Some(pool_id) = log.topics().get(1).copied() else {
            continue;
        };
        let candidate = V4SwapCandidate {
            pool_id,
            emitter: log.inner.address,
        };
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// True if `token` moved directly to or from `pool_manager` in this receipt.
///
/// V4 settles ERC-20 legs as plain `Transfer`s against the `PoolManager`
/// singleton, so this is receipt-local proof that the token really did trade
/// on V4 — available even when no candidate's `PoolKey` could be resolved,
/// which is the one case where pool selection has to give up but the venue
/// attribution shouldn't.
pub fn token_settled_against_pool_manager(
    receipt: &TransactionReceipt,
    token: Address,
    pool_manager: Address,
) -> bool {
    receipt.inner.logs().iter().any(|log| {
        matches!(
            decode_transfer(log),
            Some((t, from, to, _)) if t == token && (from == pool_manager || to == pool_manager)
        )
    })
}

/// Extract a V2/V3 [`RouteDescriptor`] for `token`'s leg of `leader`'s
/// already-classified buy or sell, from the receipt alone. `is_buy` picks
/// which Transfer direction identifies the pool counterparty (buy: token
/// flows pool -> leader; sell: leader -> pool).
///
/// V4 is deliberately NOT handled here — see [`v4_swap_candidates`] for why
/// it can't be decided from the receipt alone. This function used to return
/// a V4 route for *any* receipt containing *any* `PoolManager.Swap`, before
/// even looking at whether `token` was involved, which both invented V4
/// routes for unrelated pools and masked genuinely V3-executable tokens that
/// happened to share a transaction with a V4 swap (`docs/BUGS.md` #10).
///
/// Returns `None` if no recognizable V2/V3 evidence was found (the tx used
/// some route this extractor doesn't understand yet — the caller should
/// fall back to a registry lookup or, for V3, the factory-scan diagnostic).
pub fn extract_amm_route_from_receipt(
    receipt: &TransactionReceipt,
    leader: Address,
    token: Address,
    is_buy: bool,
) -> Option<RouteDescriptor> {
    let counterparty = receipt.inner.logs().iter().find_map(|log| {
        let (t, from, to, _) = decode_transfer(log)?;
        if t != token {
            return None;
        }
        if is_buy && to == leader {
            Some(from)
        } else if !is_buy && from == leader {
            Some(to)
        } else {
            None
        }
    })?;

    match venue_for_address(receipt, counterparty) {
        Some(VenueKind::V3) => {
            // Uniswap V3 always orders token0 < token1 by raw address value
            // — true for any V3 deployment (core invariant, not
            // factory-specific), so this needs no extra `token0()` RPC. See
            // `resolve::resolve_launch`'s prior (factory-scan) use of the
            // same fact.
            let weth: Address = crate::detector::WETH.parse().ok()?;
            let weth_is_token0 = weth < token;
            Some(RouteDescriptor::v3(
                format!("{counterparty:#x}").to_ascii_lowercase(),
                weth_is_token0,
                // Fee tier isn't recoverable from the Swap log itself
                // without decoding pool state; downstream `resolve_route`
                // fills this from a `getPool`/registry pass when it needs
                // the exact tier for the (unchanged) V3 execution path.
                0,
                ResolveSource::Receipt,
                RouteConfidence::Inferred,
            ))
        }
        Some(VenueKind::V2) => Some(RouteDescriptor::v2(
            format!("{counterparty:#x}").to_ascii_lowercase(),
            None, // resolved lazily (one token0() call) only if/when needed for pricing
            ResolveSource::Receipt,
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Bytes, LogData};

    fn addr(byte: u8) -> Address {
        let mut bytes = [0u8; 20];
        bytes[19] = byte;
        Address::from(bytes)
    }

    fn transfer_log(token: Address, from: Address, to: Address, value: u128) -> Log {
        let mut data = [0u8; 32];
        data[16..32].copy_from_slice(&value.to_be_bytes());
        Log {
            inner: alloy::primitives::Log {
                address: token,
                data: LogData::new_unchecked(
                    vec![TRANSFER_TOPIC0, from.into_word(), to.into_word()],
                    Bytes::from(data.to_vec()),
                ),
            },
            ..Default::default()
        }
    }

    fn swap_log(pool: Address, topic0: B256) -> Log {
        Log {
            inner: alloy::primitives::Log {
                address: pool,
                data: LogData::new_unchecked(vec![topic0], Bytes::new()),
            },
            ..Default::default()
        }
    }

    fn receipt_with_logs(logs: Vec<Log>) -> TransactionReceipt {
        let receipt = alloy::consensus::ReceiptWithBloom {
            receipt: alloy::consensus::Receipt {
                status: true.into(),
                cumulative_gas_used: 0,
                logs,
            },
            logs_bloom: Default::default(),
        };
        TransactionReceipt {
            inner: alloy::consensus::ReceiptEnvelope::Eip1559(receipt),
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

    fn v4_swap_log(pool_manager: Address, pool_id: B256) -> Log {
        Log {
            inner: alloy::primitives::Log {
                address: pool_manager,
                data: LogData::new_unchecked(vec![V4_SWAP_TOPIC0, pool_id], Bytes::new()),
            },
            ..Default::default()
        }
    }

    /// A `PoolManager.Swap` carrying real amounts, ABI-encoded the way V4
    /// does it: each `int128` sign-extended across a full 32-byte word.
    fn v4_swap_log_with_amounts(pool_manager: Address, amount0: i128, amount1: i128) -> Log {
        let mut data = Vec::with_capacity(64);
        for amount in [amount0, amount1] {
            let pad = if amount < 0 { 0xffu8 } else { 0x00u8 };
            data.extend_from_slice(&[pad; 16]);
            data.extend_from_slice(&amount.to_be_bytes());
        }
        // The remaining fields (sqrtPriceX96, liquidity, tick, fee) are read
        // by nobody here, but a realistic log carries them.
        data.extend_from_slice(&[0u8; 128]);
        Log {
            inner: alloy::primitives::Log {
                address: pool_manager,
                data: LogData::new_unchecked(
                    vec![V4_SWAP_TOPIC0, B256::from([7u8; 32])],
                    Bytes::from(data),
                ),
            },
            ..Default::default()
        }
    }

    #[test]
    fn v4_net_deltas_sum_a_hook_fee_skim_into_the_wallet_level_amounts() {
        // Real shape of RIP buy 0xeba2…8d25a: the swap itself, then the hook
        // taking a 1% cut as a second opposite-direction swap on the same pool.
        let pm = addr(99);
        let receipt = receipt_with_logs(vec![
            v4_swap_log_with_amounts(pm, -8_500_000_000_000_000, 233_771_933_907_000_000_000_000),
            v4_swap_log_with_amounts(pm, 85_050_000_000_000, -2_337_719_339_070_000_000_000),
        ]);
        let (net0, net1) = v4_swap_net_deltas(&receipt, pm).expect("two real swap logs");
        assert_eq!(
            net0, -8_414_950_000_000_000,
            "ETH side must net to what the wallet actually paid, not the gross swap"
        );
        assert_eq!(net1, 231_434_214_567_930_000_000_000);
    }

    #[test]
    fn v4_net_deltas_ignore_a_topic0_collision_at_another_address() {
        let pm = addr(99);
        let receipt = receipt_with_logs(vec![v4_swap_log_with_amounts(addr(98), -5_000, 7_000)]);
        assert_eq!(
            v4_swap_net_deltas(&receipt, pm),
            None,
            "only the configured PoolManager's own logs are real V4 swaps"
        );
    }

    #[test]
    fn v4_net_deltas_reject_a_truncated_swap_log() {
        let pm = addr(99);
        let receipt = receipt_with_logs(vec![v4_swap_log(pm, B256::from([1u8; 32]))]);
        assert_eq!(
            v4_swap_net_deltas(&receipt, pm),
            None,
            "a log with no amount payload must fail closed, not read as zero"
        );
    }

    #[test]
    fn v4_net_deltas_are_none_without_any_pool_manager_swap() {
        let receipt = receipt_with_logs(vec![swap_log(addr(3), V3_SWAP_TOPIC0)]);
        assert_eq!(v4_swap_net_deltas(&receipt, addr(99)), None);
    }

    #[test]
    fn signed_word_round_trips_both_signs_and_rejects_wider_values() {
        let mut positive = [0u8; 32];
        positive[16..].copy_from_slice(&42i128.to_be_bytes());
        assert_eq!(signed_word(&positive), Some(42));

        let mut negative = [0xffu8; 32];
        negative[16..].copy_from_slice(&(-42i128).to_be_bytes());
        assert_eq!(signed_word(&negative), Some(-42));

        // Set beyond the low 16 bytes: a value too wide to be an int128.
        let mut too_wide = [0u8; 32];
        too_wide[8] = 1;
        assert_eq!(signed_word(&too_wide), None);
    }

    #[test]
    fn extracts_v3_route_from_receipt_pool_swap() {
        let leader = addr(1);
        let token = addr(2);
        let pool = addr(3);
        let receipt = receipt_with_logs(vec![
            swap_log(pool, V3_SWAP_TOPIC0),
            transfer_log(token, pool, leader, 500),
        ]);
        let route = extract_amm_route_from_receipt(&receipt, leader, token, true)
            .expect("should extract a V3 route");
        assert_eq!(route.venue, VenueKind::V3);
        assert_eq!(
            route.pool_address.unwrap(),
            format!("{pool:#x}").to_ascii_lowercase()
        );
    }

    #[test]
    fn extracts_v2_route_from_receipt_pair_swap() {
        let leader = addr(1);
        let token = addr(2);
        let pool = addr(3);
        let receipt = receipt_with_logs(vec![
            swap_log(pool, V2_SWAP_TOPIC0),
            transfer_log(token, pool, leader, 500),
        ]);
        let route = extract_amm_route_from_receipt(&receipt, leader, token, true)
            .expect("should extract a V2 route");
        assert_eq!(route.venue, VenueKind::V2);
    }

    #[test]
    fn collects_every_distinct_v4_pool_in_log_order() {
        let pm = addr(99);
        let a = B256::from([1u8; 32]);
        let b = B256::from([2u8; 32]);
        let receipt = receipt_with_logs(vec![
            v4_swap_log(pm, a),
            v4_swap_log(pm, b),
            // The same pool swapping twice must not inflate the hop count.
            v4_swap_log(pm, b),
        ]);
        let candidates = v4_swap_candidates(&receipt);
        assert_eq!(
            candidates.len(),
            2,
            "repeat swaps on one pool must collapse"
        );
        assert_eq!(candidates[0].pool_id, a);
        assert_eq!(candidates[1].pool_id, b);
        assert_eq!(candidates[0].emitter, pm);
    }

    /// The shape behind `docs/BUGS.md` #10: the copied token's own pool was
    /// the LAST V4 swap in the receipt, not the first. Returning only the
    /// first match attached an unrelated pool to the trade, so every pool has
    /// to survive extraction for the caller to choose from.
    #[test]
    fn v4_candidates_are_not_truncated_to_the_first_swap() {
        let pm = addr(99);
        let first_hop = B256::from([7u8; 32]);
        let target_pool = B256::from([8u8; 32]);
        let receipt = receipt_with_logs(vec![
            v4_swap_log(pm, first_hop),
            v4_swap_log(pm, target_pool),
        ]);
        let candidates = v4_swap_candidates(&receipt);
        assert!(
            candidates.iter().any(|c| c.pool_id == target_pool),
            "the target token's pool must survive extraction even when it isn't first"
        );
    }

    #[test]
    fn no_v4_candidates_when_the_receipt_has_no_pool_manager_swap() {
        let receipt = receipt_with_logs(vec![swap_log(addr(3), V3_SWAP_TOPIC0)]);
        assert!(v4_swap_candidates(&receipt).is_empty());
    }

    /// A V4 swap for some *other* token in the same transaction must not stop
    /// the copied token's V3 pool from being extracted. Before the #10 fix,
    /// V4 short-circuited ahead of this and the executable V3 route was lost.
    #[test]
    fn v3_route_survives_an_unrelated_v4_swap_in_the_same_tx() {
        let leader = addr(1);
        let token = addr(2);
        let pool = addr(3);
        let receipt = receipt_with_logs(vec![
            v4_swap_log(addr(99), B256::from([9u8; 32])),
            swap_log(pool, V3_SWAP_TOPIC0),
            transfer_log(token, pool, leader, 500),
        ]);
        let route = extract_amm_route_from_receipt(&receipt, leader, token, true)
            .expect("an unrelated V4 swap must not mask the token's own V3 pool");
        assert_eq!(route.venue, VenueKind::V3);
    }

    #[test]
    fn detects_v4_settlement_against_the_pool_manager() {
        let leader = addr(1);
        let token = addr(2);
        let pm = addr(99);
        let receipt = receipt_with_logs(vec![transfer_log(token, pm, leader, 500)]);
        assert!(token_settled_against_pool_manager(&receipt, token, pm));
        // Another token settling against the PoolManager proves nothing about
        // this one, and neither does a different PoolManager address.
        assert!(!token_settled_against_pool_manager(&receipt, addr(5), pm));
        assert!(!token_settled_against_pool_manager(
            &receipt,
            token,
            addr(100)
        ));
    }

    #[test]
    fn returns_none_for_unrecognized_route() {
        let leader = addr(1);
        let token = addr(2);
        let receipt = receipt_with_logs(vec![transfer_log(token, addr(5), leader, 500)]);
        assert!(extract_amm_route_from_receipt(&receipt, leader, token, true).is_none());
    }
}
