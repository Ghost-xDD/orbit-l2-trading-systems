//! Assembling a [`RoutePlan`] from a receipt, using the pool metadata that
//! only the registry and the chain can supply.
//!
//! Split from the pure modules deliberately: [`plan_from_context`] is a
//! single synchronous function over data already in hand, so every path
//! decision is unit-testable offline, and this module's only extra job is
//! filling [`PoolContext`] before calling it.
//!
//! Cost discipline. `v4_pools` lookups are indexed primary-key reads and are
//! issued concurrently for the whole receipt. The genesis-spanning
//! `Initialize` fallback (~1.7s per pool) is deliberately NOT reached from
//! here: `resolve::resolve_route` already pays it once for the copied
//! token's own pool, and paying it again per intermediate hop would cost
//! more decision latency than any copytrade is worth. A hop whose key is
//! cold yields [`PlanRejection::UnknownCurrencies`] and resolves itself on
//! the next sighting, once the indexer has warmed it.

use crate::store::Store;
use crate::venues::path_link::{fundable_inputs, link_path, plan_from_legs};
use crate::venues::route_plan::{PlanRejection, RoutePlan};
use crate::venues::swap_legs::{
    amm_pools_missing_tokens, extract_swap_legs, v4_pool_ids, LegExtraction, PoolContext,
};
use alloy::primitives::Address;
use alloy::rpc::types::TransactionReceipt;
use alloy::sol;

sol! {
    #[sol(rpc)]
    contract IPoolTokens {
        function token0() external view returns (address);
        function token1() external view returns (address);
    }
}

/// Legs, or the specific reason there are none worth linking. Split out
/// because the entry and exit paths need the identical preamble and the
/// "we saw a swap we could not key" case must not be flattened into
/// "no swaps".
fn legs_or_reason(
    receipt: &TransactionReceipt,
    ctx: &PoolContext,
) -> Result<LegExtraction, PlanRejection> {
    let extraction = extract_swap_legs(receipt, ctx);
    if extraction.legs.is_empty() {
        return Err(if extraction.unresolved > 0 {
            PlanRejection::UnknownCurrencies
        } else {
            PlanRejection::NoSwaps
        });
    }
    Ok(extraction)
}

/// Sharpen a bare "unreachable" into the reason an operator can act on.
///
/// Three different situations reach `link_path`'s `NoPathToToken`, and they
/// call for three different responses: wait for the indexer (a leg we could
/// not key may have been the missing link), fund a float in another currency
/// (a complete path exists but starts somewhere we hold nothing), or
/// investigate the route (genuinely nothing reaches the token). Collapsing
/// all three into one bucket is what makes the current V4 funnel unreadable.
fn explain_unreachable(extraction: &LegExtraction, target_token: Address) -> PlanRejection {
    if extraction.unresolved > 0 {
        return PlanRejection::UnknownCurrencies;
    }
    // Only true path *starts* — a currency no other leg produces. Searching
    // from every leg's input instead would find the same multi-hop path once
    // per intermediate token, and `link_path` would correctly call that
    // ambiguous, hiding the very case this function exists to name.
    let origins: Vec<Address> = extraction
        .legs
        .iter()
        .map(|l| l.token_in)
        .filter(|t| !extraction.legs.iter().any(|l| l.token_out == *t))
        .collect();
    if link_path(&extraction.legs, &origins, target_token).is_ok() {
        return PlanRejection::InputCurrencyUnsupported;
    }
    PlanRejection::NoPathToToken
}

/// The whole synchronous decision for an entry: legs, then path, then plan,
/// then the anti-hardcode check. Every rejection this produces is a distinct,
/// operator-actionable reason.
pub fn plan_from_context(
    receipt: &TransactionReceipt,
    ctx: &PoolContext,
    pool_manager: Address,
    target_token: Address,
) -> Result<RoutePlan, PlanRejection> {
    let extraction = legs_or_reason(receipt, ctx)?;
    let indices = match link_path(&extraction.legs, &fundable_inputs(), target_token) {
        Ok(indices) => indices,
        Err(PlanRejection::NoPathToToken) => {
            return Err(explain_unreachable(&extraction, target_token))
        }
        Err(e) => return Err(e),
    };
    let plan = plan_from_legs(&extraction.legs, &indices, pool_manager)?;
    plan.verify()?;
    Ok(plan)
}

/// Like [`plan_from_context`], but starting from the token we hold rather
/// than from a currency we fund with — the exit leg's shape. Used to
/// reconstruct a leader's sell, and by later plans to build our own.
pub fn exit_plan_from_context(
    receipt: &TransactionReceipt,
    ctx: &PoolContext,
    pool_manager: Address,
    held_token: Address,
    target_currency: Address,
) -> Result<RoutePlan, PlanRejection> {
    let extraction = legs_or_reason(receipt, ctx)?;
    let indices = link_path(&extraction.legs, &[held_token], target_currency)?;
    let plan = plan_from_legs(&extraction.legs, &indices, pool_manager)?;
    plan.verify()?;
    Ok(plan)
}

/// Fill the pool metadata the planners need: every V4 `PoolKey` from the
/// `v4_pools` registry (concurrently), plus `token0`/`token1` for any V3/V2
/// pool whose pair could not be read from the receipt's own transfers.
pub async fn resolve_pool_context(
    rpc: &str,
    store: &Store,
    receipt: &TransactionReceipt,
) -> PoolContext {
    let mut ctx = PoolContext::default();

    let ids = v4_pool_ids(receipt);
    let lookups = ids.iter().map(|&pool_id| async move {
        let pool_id_str = format!("{pool_id:#x}");
        let key = match store.get_v4_pool(&pool_id_str).await {
            // The stored key is re-verified against the `PoolId` on every
            // read: a row is only as trustworthy as the pass that wrote it.
            Ok(Some(key)) if key.verify(pool_id) => Some(key),
            Ok(Some(_)) => {
                tracing::warn!(pool_id = %pool_id_str, "v4_pools row failed PoolId verification; ignoring it");
                None
            }
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(pool_id = %pool_id_str, ?e, "v4_pools lookup failed while building a route plan");
                None
            }
        };
        (pool_id, key)
    });
    for (pool_id, key) in futures_util::future::join_all(lookups).await {
        if let Some(key) = key {
            ctx.v4_keys.insert(pool_id, key);
        }
    }

    // Expected to be empty for ordinary trades: both sides of a V2/V3 swap
    // normally appear as transfers across the pool in the same receipt.
    for pool in amm_pools_missing_tokens(receipt) {
        if let Some(pair) = fetch_pool_tokens(rpc, pool).await {
            ctx.v3_tokens.insert(pool, pair);
        }
    }

    ctx
}

async fn fetch_pool_tokens(rpc: &str, pool: Address) -> Option<(Address, Address)> {
    let provider = crate::chain::http_provider(rpc).ok()?;
    let contract = IPoolTokens::new(pool, &provider);
    let token0 = contract.token0().call().await.ok()?._0;
    let token1 = contract.token1().call().await.ok()?._0;
    Some(if token0 < token1 {
        (token0, token1)
    } else {
        (token1, token0)
    })
}

/// Build and verify the plan for `target_token`'s leg of this receipt.
pub async fn build_route_plan(
    rpc: &str,
    store: &Store,
    pool_manager: Option<Address>,
    receipt: &TransactionReceipt,
    target_token: Address,
) -> Result<RoutePlan, PlanRejection> {
    // Without a configured singleton there is nothing to check a V4 `Swap`
    // emitter against, and an unchecked emitter is not evidence of anything.
    let Some(pool_manager) = pool_manager else {
        return Err(PlanRejection::PoolManagerUnconfigured);
    };
    let ctx = resolve_pool_context(rpc, store, receipt).await;
    plan_from_context(receipt, &ctx, pool_manager, target_token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::route_plan::NATIVE;
    use crate::venues::PoolKey;
    use alloy::primitives::B256;

    fn addr(byte: u8) -> Address {
        let mut bytes = [0u8; 20];
        bytes[19] = byte;
        Address::from(bytes)
    }

    fn key_for(a: Address, b: Address) -> PoolKey {
        let (c0, c1) = if a < b { (a, b) } else { (b, a) };
        PoolKey {
            currency0: format!("{c0:#x}"),
            currency1: format!("{c1:#x}"),
            fee: 3_000,
            tick_spacing: 60,
            hooks: format!("{:#x}", Address::ZERO),
        }
    }

    #[test]
    fn plan_from_context_builds_a_verified_single_hop_plan() {
        let pm = addr(99);
        let token = addr(50);
        let key = key_for(NATIVE, token);
        let pool_id = key.derive_pool_id().unwrap();
        let mut ctx = PoolContext::default();
        ctx.v4_keys.insert(pool_id, key);

        let receipt = super::tests_support::receipt_with_v4_swap(pm, pool_id, -1_000, 2_000);
        let plan = plan_from_context(&receipt, &ctx, pm, token).expect("should build a plan");
        assert_eq!(plan.hop_count(), 1);
        assert_eq!(plan.input_currency(), NATIVE);
        assert_eq!(plan.output_token(), token);
        assert_eq!(plan.verify(), Ok(()));
    }

    /// A V4 swap whose key the registry has not warmed yet is retryable, and
    /// has to say so — `plan_no_swaps` would imply there was nothing to find,
    /// which would send an operator looking for the wrong problem.
    #[test]
    fn plan_from_context_reports_unknown_currencies_for_an_unkeyed_v4_swap() {
        let pm = addr(99);
        let receipt =
            super::tests_support::receipt_with_v4_swap(pm, B256::from([7u8; 32]), -1_000, 2_000);
        assert_eq!(
            plan_from_context(&receipt, &PoolContext::default(), pm, addr(50)).unwrap_err(),
            PlanRejection::UnknownCurrencies
        );
    }

    #[test]
    fn plan_from_context_reports_no_swaps_when_the_receipt_has_none() {
        let receipt = super::tests_support::receipt_with_logs(vec![]);
        assert_eq!(
            plan_from_context(&receipt, &PoolContext::default(), addr(99), addr(50)).unwrap_err(),
            PlanRejection::NoSwaps
        );
    }

    /// A leader who entered from a currency we hold no float of produces a
    /// complete, valid path that we simply cannot pay for. Reporting that as
    /// "no path to token" would hide a real, addressable gap (fund a float in
    /// that currency) behind a reason that implies a routing bug.
    #[test]
    fn plan_from_context_distinguishes_an_unfundable_input_from_a_missing_path() {
        let pm = addr(99);
        let usdc = addr(70);
        let token = addr(50);
        let key = key_for(usdc, token);
        let pool_id = key.derive_pool_id().unwrap();
        let mut ctx = PoolContext::default();
        ctx.v4_keys.insert(pool_id, key);

        // amount0 negative means currency0 is the input; key_for sorts, so
        // pick the sign that makes `usdc` the input.
        let (a0, a1) = if usdc < token {
            (-1_000, 2_000)
        } else {
            (2_000, -1_000)
        };
        let receipt = super::tests_support::receipt_with_v4_swap(pm, pool_id, a0, a1);

        assert_eq!(
            plan_from_context(&receipt, &ctx, pm, token).unwrap_err(),
            PlanRejection::InputCurrencyUnsupported
        );
    }

    /// The same judgment has to survive a multi-hop path. Searching from
    /// every leg's input would find this route twice — once from `usdc`, once
    /// from the intermediate token — and report it as ambiguous instead of
    /// unfundable.
    #[test]
    fn an_unfundable_input_is_still_named_correctly_on_a_multi_hop_path() {
        let pm = addr(99);
        let usdc = addr(70);
        let mid = addr(60);
        let token = addr(50);

        let mut ctx = PoolContext::default();
        let mut logs = Vec::new();
        for (a, b) in [(usdc, mid), (mid, token)] {
            let key = key_for(a, b);
            let pool_id = key.derive_pool_id().unwrap();
            ctx.v4_keys.insert(pool_id, key);
            // Negative marks the input, so put the negative on `a`'s side.
            let (a0, a1) = if a < b {
                (-1_000, 2_000)
            } else {
                (2_000, -1_000)
            };
            logs.push(super::tests_support::v4_swap_log(pm, pool_id, a0, a1));
        }
        let receipt = super::tests_support::receipt_with_logs(logs);

        assert_eq!(
            plan_from_context(&receipt, &ctx, pm, token).unwrap_err(),
            PlanRejection::InputCurrencyUnsupported
        );
    }

    #[test]
    fn exit_plan_starts_from_the_held_token() {
        let pm = addr(99);
        let token = addr(50);
        let key = key_for(NATIVE, token);
        let pool_id = key.derive_pool_id().unwrap();
        let mut ctx = PoolContext::default();
        ctx.v4_keys.insert(pool_id, key);

        // Selling: the caller owes the token (negative on the token side) and
        // receives native. `key_for` sorted NATIVE first, so amount1 is the
        // token side.
        let receipt = super::tests_support::receipt_with_v4_swap(pm, pool_id, 1_000, -2_000);
        let plan = exit_plan_from_context(&receipt, &ctx, pm, token, NATIVE)
            .expect("the exit leg should build");
        assert_eq!(plan.input_currency(), token);
        assert_eq!(plan.output_token(), NATIVE);
        assert_eq!(plan.verify(), Ok(()));
    }
}

/// Log/receipt builders for the tests above.
#[cfg(test)]
mod tests_support {
    use alloy::primitives::{b256, Address, Bytes, LogData, B256, I256};
    use alloy::rpc::types::{Log, TransactionReceipt};

    const V4_SWAP_TOPIC0: B256 =
        b256!("40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f");

    pub(super) fn receipt_with_logs(logs: Vec<Log>) -> TransactionReceipt {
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

    pub(super) fn v4_swap_log(
        pool_manager: Address,
        pool_id: B256,
        amount0: i128,
        amount1: i128,
    ) -> Log {
        let mut data = Vec::new();
        data.extend_from_slice(&I256::try_from(amount0).unwrap().to_be_bytes::<32>());
        data.extend_from_slice(&I256::try_from(amount1).unwrap().to_be_bytes::<32>());
        data.extend_from_slice(&[0u8; 32 * 4]); // sqrtPriceX96, liquidity, tick, fee
        Log {
            inner: alloy::primitives::Log {
                address: pool_manager,
                data: LogData::new_unchecked(
                    vec![V4_SWAP_TOPIC0, pool_id, Address::ZERO.into_word()],
                    Bytes::from(data),
                ),
            },
            ..Default::default()
        }
    }

    pub(super) fn receipt_with_v4_swap(
        pool_manager: Address,
        pool_id: B256,
        amount0: i128,
        amount1: i128,
    ) -> TransactionReceipt {
        receipt_with_logs(vec![v4_swap_log(pool_manager, pool_id, amount0, amount1)])
    }
}
