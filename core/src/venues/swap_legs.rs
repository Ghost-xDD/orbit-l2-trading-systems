//! Normalized swap legs — every swap in a receipt reduced to "this token
//! went in, that token came out, on this pool".
//!
//! `venues::extract` answers a narrower question (which single pool did the
//! copied token trade against) and answers it from ERC-20 `Transfer`
//! counterparties. That is the wrong primitive for a multi-hop path: the
//! intermediate token of a two-hop route never touches the leader's wallet,
//! and the final token need not either — in the reference CARCAT buy the
//! output settles to `0x3391a3…c07d`, not to the leader address. So this
//! module reads the *swap events* instead, which are present for every hop
//! regardless of who ends up holding the proceeds.
//!
//! The two sign conventions are the trap here, and they are opposites:
//!
//! - **V3** `Swap(sender, recipient, int256 amount0, int256 amount1, …)` is
//!   POOL-perspective. Positive means the token flowed into the pool, so a
//!   positive amount marks the input.
//! - **V4** `Swap(id, sender, int128 amount0, int128 amount1, …)` is
//!   CALLER-perspective — `PoolManager` emits the swapper's own
//!   `BalanceDelta`. Negative means the caller owed that currency, so a
//!   negative amount marks the input.
//!
//! Verified against `core/tests/fixtures/v4/carcat_buy_receipt.json`
//! (`amount0 = -588060000000000000` native ETH in, `amount1 =
//! +6234077144391783290081438` CARCAT out) rather than assumed from the ABI.
//!
//! Related but not a substitute: `extract::v4_swap_net_deltas` sums every V4
//! `Swap` in the receipt into a single `(currency0, currency1)` pair. That is
//! the right answer for "what did the wallet pay and receive", and the wrong
//! one here — across a multi-hop route each pool has different currencies, so
//! the sum is not a quantity about any one pool. This module keeps the logs
//! separate precisely because the per-pool identity is the thing being
//! reconstructed.

use crate::venues::extract::{
    signed_word, TRANSFER_TOPIC0, V2_SWAP_TOPIC0, V3_SWAP_TOPIC0, V4_SWAP_TOPIC0,
};
use crate::venues::PoolKey;
use alloy::primitives::{Address, B256, U256};
use alloy::rpc::types::{Log, TransactionReceipt};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegVenue {
    V2,
    V3,
    V4,
}

/// One decoded swap, with its direction resolved to concrete tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapLeg {
    pub venue: LegVenue,
    pub token_in: Address,
    pub token_out: Address,
    /// V2/V3: the pool or pair contract.
    pub v3_pool: Option<Address>,
    /// V4 only.
    pub pool_id: Option<B256>,
    /// V4 only — already verified against `pool_id` by whoever filled
    /// [`PoolContext`].
    pub pool_key: Option<PoolKey>,
    /// The log's own emitter, so a caller can insist a V4 leg really came
    /// from the configured `PoolManager` and not from a topic0 collision.
    pub emitter: Address,
}

/// Pool metadata that cannot be read from the receipt alone. Both maps are
/// optional inputs: V3/V2 currencies are derived receipt-locally by default
/// and `v3_tokens` only covers the residue, while `v4_keys` is required for
/// any V4 leg because `fee`/`tickSpacing`/`hooks` exist nowhere in a `Swap`
/// log.
#[derive(Debug, Default, Clone)]
pub struct PoolContext {
    pub v4_keys: HashMap<B256, PoolKey>,
    pub v3_tokens: HashMap<Address, (Address, Address)>,
}

/// The legs we understood, plus a count of the ones we didn't. The count
/// matters: "no V4 leg here" and "a V4 leg we couldn't key" lead to
/// different rejection reasons and different operational follow-ups.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LegExtraction {
    pub legs: Vec<SwapLeg>,
    pub unresolved: usize,
}

fn decode_transfer(log: &Log) -> Option<(Address, Address, Address)> {
    let topics = log.topics();
    if topics.len() < 3 || topics[0] != TRANSFER_TOPIC0 {
        return None;
    }
    Some((
        log.inner.address,
        Address::from_word(topics[1]),
        Address::from_word(topics[2]),
    ))
}

/// The `index`-th ABI word of `data`, read as a signed amount.
///
/// Delegates to `extract::signed_word`, which additionally checks that the
/// value really is sign-extended across the full 32 bytes and rejects the
/// word otherwise. V3's amounts are declared `int256` but no real pool
/// balance approaches `i128::MAX`, so the narrower type is safe here and
/// keeps one decoder for both venues.
fn signed_amount(data: &[u8], index: usize) -> Option<i128> {
    let start = index * 32;
    signed_word(data.get(start..start + 32)?)
}

fn unsigned_word(data: &[u8], index: usize) -> Option<U256> {
    let start = index * 32;
    Some(U256::from_be_slice(data.get(start..start + 32)?))
}

/// A V3/V2 pool's `(token0, token1)`, read from the ERC-20 `Transfer`s that
/// crossed it in this same receipt. Both venues guarantee `token0 < token1`
/// by raw address value, so sorting the two distinct tokens that touched the
/// pool reconstructs the pair with no RPC. `None` unless exactly two
/// distinct tokens moved — three or one means something happened here this
/// function does not model, and guessing would invent a hop.
pub fn pool_tokens_from_receipt(
    receipt: &TransactionReceipt,
    pool: Address,
) -> Option<(Address, Address)> {
    let mut tokens: Vec<Address> = Vec::new();
    for log in receipt.inner.logs() {
        if let Some((token, from, to)) = decode_transfer(log) {
            if (from == pool || to == pool) && !tokens.contains(&token) {
                tokens.push(token);
            }
        }
    }
    if tokens.len() != 2 {
        return None;
    }
    tokens.sort();
    Some((tokens[0], tokens[1]))
}

/// Every distinct V4 `PoolId` that swapped in this receipt, in log order —
/// the input to the async key resolution in Task 5.
pub fn v4_pool_ids(receipt: &TransactionReceipt) -> Vec<B256> {
    let mut out: Vec<B256> = Vec::new();
    for log in receipt.inner.logs() {
        if log.topics().first() != Some(&V4_SWAP_TOPIC0) {
            continue;
        }
        if let Some(&pool_id) = log.topics().get(1) {
            if !out.contains(&pool_id) {
                out.push(pool_id);
            }
        }
    }
    out
}

/// V2/V3 pool addresses that emitted a swap in this receipt but whose
/// `(token0, token1)` could not be reconstructed from its transfers — the
/// only pools worth spending an RPC round trip on. Restricted to addresses
/// that actually emitted a V2/V3 `Swap`, so a token contract that merely
/// appeared in a `Transfer` is never sent a `token0()` call it cannot answer.
pub fn amm_pools_missing_tokens(receipt: &TransactionReceipt) -> Vec<Address> {
    let mut out: Vec<Address> = Vec::new();
    for log in receipt.inner.logs() {
        let Some(topic0) = log.topics().first().copied() else {
            continue;
        };
        if topic0 != V3_SWAP_TOPIC0 && topic0 != V2_SWAP_TOPIC0 {
            continue;
        }
        let pool = log.inner.address;
        if pool_tokens_from_receipt(receipt, pool).is_none() && !out.contains(&pool) {
            out.push(pool);
        }
    }
    out
}

fn pair_for(
    receipt: &TransactionReceipt,
    ctx: &PoolContext,
    pool: Address,
) -> Option<(Address, Address)> {
    ctx.v3_tokens
        .get(&pool)
        .copied()
        .or_else(|| pool_tokens_from_receipt(receipt, pool))
}

fn decode_v3_leg(log: &Log, pair: (Address, Address)) -> Option<SwapLeg> {
    let data = log.data().data.as_ref();
    let amount0 = signed_amount(data, 0)?;
    let amount1 = signed_amount(data, 1)?;
    let (token0, token1) = pair;
    // Pool-perspective: the positive side flowed in.
    let (token_in, token_out) = if amount0.is_positive() && amount1.is_negative() {
        (token0, token1)
    } else if amount1.is_positive() && amount0.is_negative() {
        (token1, token0)
    } else {
        return None;
    };
    Some(SwapLeg {
        venue: LegVenue::V3,
        token_in,
        token_out,
        v3_pool: Some(log.inner.address),
        pool_id: None,
        pool_key: None,
        emitter: log.inner.address,
    })
}

fn decode_v2_leg(log: &Log, pair: (Address, Address)) -> Option<SwapLeg> {
    let data = log.data().data.as_ref();
    let amount0_in = unsigned_word(data, 0)?;
    let amount1_in = unsigned_word(data, 1)?;
    let amount0_out = unsigned_word(data, 2)?;
    let amount1_out = unsigned_word(data, 3)?;
    let (token0, token1) = pair;
    let (token_in, token_out) = if !amount0_in.is_zero() && !amount1_out.is_zero() {
        (token0, token1)
    } else if !amount1_in.is_zero() && !amount0_out.is_zero() {
        (token1, token0)
    } else {
        return None;
    };
    Some(SwapLeg {
        venue: LegVenue::V2,
        token_in,
        token_out,
        v3_pool: Some(log.inner.address),
        pool_id: None,
        pool_key: None,
        emitter: log.inner.address,
    })
}

fn decode_v4_leg(log: &Log, pool_id: B256, key: &PoolKey) -> Option<SwapLeg> {
    let data = log.data().data.as_ref();
    let amount0 = signed_amount(data, 0)?;
    let amount1 = signed_amount(data, 1)?;
    let currency0: Address = key.currency0.parse().ok()?;
    let currency1: Address = key.currency1.parse().ok()?;
    // Caller-perspective: the negative side is what the caller owed, i.e.
    // the input. This is the opposite of V3 above — see the module doc.
    let (token_in, token_out) = if amount0.is_negative() && amount1.is_positive() {
        (currency0, currency1)
    } else if amount1.is_negative() && amount0.is_positive() {
        (currency1, currency0)
    } else {
        return None;
    };
    Some(SwapLeg {
        venue: LegVenue::V4,
        token_in,
        token_out,
        v3_pool: None,
        pool_id: Some(pool_id),
        pool_key: Some(key.clone()),
        emitter: log.inner.address,
    })
}

/// Decode every swap in `receipt` into a normalized leg. Legs whose
/// direction or currencies could not be established are counted in
/// [`LegExtraction::unresolved`] and omitted — never guessed at, because a
/// fabricated hop would be indistinguishable from a real one downstream.
pub fn extract_swap_legs(receipt: &TransactionReceipt, ctx: &PoolContext) -> LegExtraction {
    let mut out = LegExtraction::default();
    for log in receipt.inner.logs() {
        let Some(topic0) = log.topics().first().copied() else {
            continue;
        };
        let leg = if topic0 == V4_SWAP_TOPIC0 {
            match log.topics().get(1).copied() {
                Some(pool_id) => ctx
                    .v4_keys
                    .get(&pool_id)
                    .and_then(|key| decode_v4_leg(log, pool_id, key)),
                None => None,
            }
        } else if topic0 == V3_SWAP_TOPIC0 {
            pair_for(receipt, ctx, log.inner.address).and_then(|pair| decode_v3_leg(log, pair))
        } else if topic0 == V2_SWAP_TOPIC0 {
            pair_for(receipt, ctx, log.inner.address).and_then(|pair| decode_v2_leg(log, pair))
        } else {
            continue;
        };
        match leg {
            Some(leg) => out.legs.push(leg),
            None => out.unresolved += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::route_plan::NATIVE;
    use alloy::primitives::{Bytes, LogData, I256};

    fn addr(byte: u8) -> Address {
        let mut bytes = [0u8; 20];
        bytes[19] = byte;
        Address::from(bytes)
    }

    /// `I256::to_be_bytes` is generic over the output width, so the width has
    /// to be named explicitly — an ABI word is always 32 bytes regardless of
    /// whether the declared Solidity type was `int128` or `int256`.
    fn word(v: i128) -> [u8; 32] {
        I256::try_from(v).unwrap().to_be_bytes::<32>()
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

    fn v3_swap_log(pool: Address, amount0: i128, amount1: i128) -> Log {
        let mut data = Vec::new();
        data.extend_from_slice(&word(amount0));
        data.extend_from_slice(&word(amount1));
        data.extend_from_slice(&[0u8; 32 * 3]); // sqrtPriceX96, liquidity, tick
        Log {
            inner: alloy::primitives::Log {
                address: pool,
                data: LogData::new_unchecked(
                    vec![V3_SWAP_TOPIC0, addr(1).into_word(), addr(1).into_word()],
                    Bytes::from(data),
                ),
            },
            ..Default::default()
        }
    }

    fn v4_swap_log(pool_manager: Address, pool_id: B256, amount0: i128, amount1: i128) -> Log {
        let mut data = Vec::new();
        data.extend_from_slice(&word(amount0));
        data.extend_from_slice(&word(amount1));
        data.extend_from_slice(&[0u8; 32 * 4]); // sqrtPriceX96, liquidity, tick, fee
        Log {
            inner: alloy::primitives::Log {
                address: pool_manager,
                data: LogData::new_unchecked(
                    vec![V4_SWAP_TOPIC0, pool_id, addr(1).into_word()],
                    Bytes::from(data),
                ),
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

    fn key_for(c0: Address, c1: Address) -> PoolKey {
        PoolKey {
            currency0: format!("{c0:#x}"),
            currency1: format!("{c1:#x}"),
            fee: 3_000,
            tick_spacing: 60,
            hooks: format!("{:#x}", Address::ZERO),
        }
    }

    /// V3's `Swap.amount0/amount1` are POOL-perspective: a positive amount
    /// flowed INTO the pool, so it is the swap input.
    #[test]
    fn v3_leg_reads_amounts_from_the_pools_perspective() {
        let pool = addr(10);
        let token0 = addr(2);
        let token1 = addr(3);
        let receipt = receipt_with_logs(vec![
            transfer_log(token0, addr(1), pool, 100),
            transfer_log(token1, pool, addr(1), 900),
            v3_swap_log(pool, 100, -900),
        ]);
        let out = extract_swap_legs(&receipt, &PoolContext::default());
        assert_eq!(out.legs.len(), 1);
        assert_eq!(out.legs[0].venue, LegVenue::V3);
        assert_eq!(
            out.legs[0].token_in, token0,
            "positive amount0 means token0 went in"
        );
        assert_eq!(out.legs[0].token_out, token1);
        assert_eq!(out.legs[0].v3_pool, Some(pool));
    }

    #[test]
    fn v3_leg_reverses_when_token1_is_the_input() {
        let pool = addr(10);
        let token0 = addr(2);
        let token1 = addr(3);
        let receipt = receipt_with_logs(vec![
            transfer_log(token1, addr(1), pool, 900),
            transfer_log(token0, pool, addr(1), 100),
            v3_swap_log(pool, -100, 900),
        ]);
        let out = extract_swap_legs(&receipt, &PoolContext::default());
        assert_eq!(out.legs[0].token_in, token1);
        assert_eq!(out.legs[0].token_out, token0);
    }

    /// V4's amounts are CALLER-perspective — the exact opposite of V3.
    /// Negative means the caller owed that currency, so it is the input.
    /// Pinned against the live CARCAT buy (see the integration test in Task
    /// 7): amount0 = -0.58806e18 native in, amount1 = +6_234_077e18 out.
    #[test]
    fn v4_leg_reads_amounts_from_the_callers_perspective() {
        let pm = addr(99);
        let pool_id = B256::from([7u8; 32]);
        let token = addr(50);
        let key = key_for(NATIVE, token);
        let mut ctx = PoolContext::default();
        ctx.v4_keys.insert(pool_id, key.clone());

        let receipt = receipt_with_logs(vec![v4_swap_log(pm, pool_id, -588_060, 6_234_077)]);
        let out = extract_swap_legs(&receipt, &ctx);
        assert_eq!(out.legs.len(), 1);
        assert_eq!(out.legs[0].venue, LegVenue::V4);
        assert_eq!(
            out.legs[0].token_in, NATIVE,
            "negative amount0 means the caller paid currency0"
        );
        assert_eq!(out.legs[0].token_out, token);
        assert_eq!(out.legs[0].pool_id, Some(pool_id));
        assert_eq!(out.legs[0].pool_key, Some(key));
        assert_eq!(out.legs[0].emitter, pm);
    }

    #[test]
    fn v4_leg_is_unresolved_without_a_pool_key() {
        let receipt = receipt_with_logs(vec![v4_swap_log(addr(99), B256::from([7u8; 32]), -1, 2)]);
        let out = extract_swap_legs(&receipt, &PoolContext::default());
        assert!(out.legs.is_empty());
        assert_eq!(
            out.unresolved, 1,
            "an unkeyed V4 swap must be counted, not dropped silently"
        );
    }

    /// A V2 pair on the path has to be visible so the plan can be rejected
    /// as `plan_unsupported_venue` rather than as "no path found" — the two
    /// call for completely different follow-up work.
    #[test]
    fn v2_legs_are_extracted_so_the_path_can_reject_them_by_name() {
        let pair = addr(20);
        let token0 = addr(2);
        let token1 = addr(3);
        let mut data = Vec::new();
        data.extend_from_slice(&word(100)); // amount0In
        data.extend_from_slice(&[0u8; 32]); // amount1In
        data.extend_from_slice(&[0u8; 32]); // amount0Out
        data.extend_from_slice(&word(900)); // amount1Out
        let swap = Log {
            inner: alloy::primitives::Log {
                address: pair,
                data: LogData::new_unchecked(
                    vec![V2_SWAP_TOPIC0, addr(1).into_word(), addr(1).into_word()],
                    Bytes::from(data),
                ),
            },
            ..Default::default()
        };
        let receipt = receipt_with_logs(vec![
            transfer_log(token0, addr(1), pair, 100),
            transfer_log(token1, pair, addr(1), 900),
            swap,
        ]);
        let out = extract_swap_legs(&receipt, &PoolContext::default());
        assert_eq!(out.legs.len(), 1);
        assert_eq!(out.legs[0].venue, LegVenue::V2);
        assert_eq!(out.legs[0].token_in, token0);
        assert_eq!(out.legs[0].token_out, token1);
    }

    #[test]
    fn pool_tokens_from_receipt_sorts_the_pair_by_address() {
        let pool = addr(10);
        let low = addr(2);
        let high = addr(3);
        let receipt = receipt_with_logs(vec![
            transfer_log(high, addr(1), pool, 900),
            transfer_log(low, pool, addr(1), 100),
        ]);
        assert_eq!(pool_tokens_from_receipt(&receipt, pool), Some((low, high)));
    }

    #[test]
    fn pool_tokens_from_receipt_declines_when_the_pair_is_not_exactly_two() {
        let pool = addr(10);
        let receipt = receipt_with_logs(vec![
            transfer_log(addr(2), addr(1), pool, 1),
            transfer_log(addr(3), pool, addr(1), 1),
            transfer_log(addr(4), pool, addr(1), 1),
        ]);
        assert_eq!(pool_tokens_from_receipt(&receipt, pool), None);
    }

    #[test]
    fn explicit_v3_tokens_override_receipt_derivation() {
        let pool = addr(10);
        let token0 = addr(2);
        let token1 = addr(3);
        let mut ctx = PoolContext::default();
        ctx.v3_tokens.insert(pool, (token0, token1));
        // No Transfer logs at all — receipt-local derivation cannot work here.
        let receipt = receipt_with_logs(vec![v3_swap_log(pool, 100, -900)]);
        let out = extract_swap_legs(&receipt, &ctx);
        assert_eq!(out.legs.len(), 1);
        assert_eq!(out.legs[0].token_in, token0);
    }

    /// The RPC fallback list must name only AMM pools whose pair we failed to
    /// reconstruct — never a token contract that happened to emit a Transfer,
    /// which would send `token0()`/`token1()` calls to addresses that have no
    /// such methods.
    #[test]
    fn amm_pools_missing_tokens_names_only_undecodable_pools() {
        let pool = addr(10);
        let token = addr(2);
        // A swap with only one Transfer crossing the pool: the pair cannot be
        // reconstructed, so this pool needs an RPC read.
        let receipt = receipt_with_logs(vec![
            transfer_log(token, addr(1), pool, 100),
            v3_swap_log(pool, 100, -900),
        ]);
        assert_eq!(amm_pools_missing_tokens(&receipt), vec![pool]);

        // The same swap with both transfers present needs nothing.
        let complete = receipt_with_logs(vec![
            transfer_log(token, addr(1), pool, 100),
            transfer_log(addr(3), pool, addr(1), 900),
            v3_swap_log(pool, 100, -900),
        ]);
        assert!(amm_pools_missing_tokens(&complete).is_empty());
    }

    #[test]
    fn v4_pool_ids_collects_each_distinct_pool_once() {
        let pm = addr(99);
        let a = B256::from([1u8; 32]);
        let b = B256::from([2u8; 32]);
        let receipt = receipt_with_logs(vec![
            v4_swap_log(pm, a, -1, 2),
            v4_swap_log(pm, b, -1, 2),
            v4_swap_log(pm, b, -1, 2),
        ]);
        assert_eq!(v4_pool_ids(&receipt), vec![a, b]);
    }

    /// A swap whose amounts have the same sign on both sides is not a swap
    /// we understand (a donation, a hook artifact, a decode error). Guessing
    /// its direction would put a fabricated hop on the path.
    #[test]
    fn legs_with_nonsensical_amount_signs_are_unresolved() {
        let pool = addr(10);
        let receipt = receipt_with_logs(vec![
            transfer_log(addr(2), addr(1), pool, 1),
            transfer_log(addr(3), pool, addr(1), 1),
            v3_swap_log(pool, 100, 900),
        ]);
        let out = extract_swap_legs(&receipt, &PoolContext::default());
        assert!(out.legs.is_empty());
        assert_eq!(out.unresolved, 1);
    }
}
