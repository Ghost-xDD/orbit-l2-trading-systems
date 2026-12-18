//! Venue-dispatching Layer B ("just a mark price, not a simulated fill")
//! quote adapter.
//!
//! This is deliberately the ONLY new indirection this plan introduces on
//! top of the pre-existing, unchanged V3 code paths (`chain`,
//! `execution::{paper, executor, manager}`, `outcomes`, `server`) — those
//! keep calling `chain::pool_price_weth_per_token` directly exactly as
//! before, because every position they touch is (today) always a V3
//! position and re-routing working code through a trait for a hypothetical
//! future venue would be needless churn per the plan's "preserve current
//! V3 behavior unchanged" requirement. `mark_price_weth` exists for the ONE
//! new caller that genuinely needs to be venue-agnostic:
//! `copytrade::watcher`'s handling of an `Observed` (no execution adapter)
//! route, so a V2-routed leader trade we can't copy still gets a real mark
//! price on the dashboard instead of a blank "our mark" column.
//!
//! Simulated-fill/round-trip simulation and live execution are NOT part of
//! this adapter — only V3 has those (see `venues` module doc comment for
//! why V2/V4 don't yet).

use super::descriptor::{RouteDescriptor, VenueKind};
use crate::chain;
use alloy::primitives::Address;
use alloy::sol;

sol! {
    #[sol(rpc)]
    contract IUniswapV2Pair {
        function getReserves() external view returns (uint112 reserve0, uint112 reserve1, uint32 blockTimestampLast);
        function token0() external view returns (address);
    }
}

/// Best-effort Layer B mark price (WETH per token) for whatever route
/// `resolve_route` identified. `None` for any venue/route shape this
/// module can't price yet — callers must treat that as "no mark
/// available", never as zero. `pool_manager` is the configured
/// `V4_POOL_MANAGER` address (needed only for `VenueKind::V4`, via
/// `extsload` — see `venues::pool_key`'s Phase 0/1 doc comments).
pub async fn mark_price_weth(
    rpc: &str,
    route: &RouteDescriptor,
    pool_manager: Option<Address>,
) -> Option<f64> {
    match route.venue {
        VenueKind::V3 => {
            let pool: Address = route.pool_address.as_ref()?.parse().ok()?;
            let weth_is_token0 = route.weth_is_token0?;
            chain::pool_price_weth_per_token(rpc, pool, weth_is_token0)
                .await
                .ok()
        }
        VenueKind::V2 => v2_mark_price(rpc, route).await,
        VenueKind::V4 => v4_mark_price(rpc, route, pool_manager?).await,
        VenueKind::Unknown => None,
    }
}

/// V4 mark price via a live `slot0` read (§4.2/Phase 1) — reuses the exact
/// same `sqrtPriceX96` -> WETH-per-token conversion as V3's mark (native
/// ETH's `address(0)` is treated as WETH-equivalent for pricing purposes,
/// per §2.3: no wrap/unwrap cost is priced into a Layer B mark). `None` if
/// the route has no verified `PoolKey` yet, or if neither currency in the
/// pool is WETH/native (a token-token pool — out of scope, no direct WETH
/// price without a multi-hop route the resolver doesn't build today).
async fn v4_mark_price(rpc: &str, route: &RouteDescriptor, pool_manager: Address) -> Option<f64> {
    let key = route.pool_key.as_ref()?;
    let pool_id: alloy::primitives::B256 = route.pool_id.as_ref()?.parse().ok()?;
    let weth_is_currency0 = key.weth_is_currency0()?;
    let slot0 = super::pool_key::read_slot0(rpc, pool_manager, pool_id)
        .await
        .ok()?;
    Some(chain::weth_price_from_sqrt_price_x96(
        slot0.sqrt_price_x96,
        weth_is_currency0,
    ))
}

/// V2 mid-price from live reserves: `reserve(WETH) / reserve(token)`. This
/// is a spot constant-product ratio, NOT a simulated fill at our actual
/// trade size — live sizing/gating uses `venues::v2_sim` round-trip instead.
async fn v2_mark_price(rpc: &str, route: &RouteDescriptor) -> Option<f64> {
    let pool: Address = route.pool_address.as_ref()?.parse().ok()?;
    let provider = crate::chain::http_provider(rpc).ok()?;
    let pair = IUniswapV2Pair::new(pool, &provider);
    let weth_is_token0 = match route.weth_is_token0 {
        Some(v) => v,
        None => {
            let weth: Address = crate::detector::WETH.parse().ok()?;
            let t0 = pair.token0().call().await.ok()?._0;
            t0 == weth
        }
    };
    let reserves = pair.getReserves().call().await.ok()?;
    let (weth_reserve, token_reserve) = if weth_is_token0 {
        (reserves.reserve0, reserves.reserve1)
    } else {
        (reserves.reserve1, reserves.reserve0)
    };
    if token_reserve.is_zero() {
        return None;
    }
    let weth_f: f64 = weth_reserve.to_string().parse().ok()?;
    let token_f: f64 = token_reserve.to_string().parse().ok()?;
    if token_f <= 0.0 {
        return None;
    }
    Some(weth_f / token_f)
}
