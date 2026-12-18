//! Bounded watch for a launch's pool to cross the minimum-liquidity floor.
//!
//! Verified live against Robinhood Chain (2026-07-12): every launch's initial
//! `Mint` is entirely one-sided (all meme token, zero WETH), and across a
//! pool's full history there is never a second `Mint` — WETH accumulates
//! purely through organic buy-swaps. So there is no liquidity-add *event* to
//! subscribe to; the only honest signal is the swap stream itself. This
//! reuses `chain::swaps::stream_pool_swaps` (the same feed already wired for
//! scoring) rather than a separate `Mint` subscription.

use crate::chain::swaps::{stream_pool_swaps, SwapEvent};
use alloy::primitives::Address;
use std::time::Duration;
use tokio::sync::mpsc;

/// Watches `pool`'s live swaps, tracking a running WETH-balance estimate that
/// starts at `starting_weth_wei` and moves with each swap (up on buys, down
/// on sells — see [`estimate_after_swap`]). Returns `true` as soon as the
/// estimate crosses `min_liq_wei`, or `false` if `ttl` elapses first (the
/// caller should then treat the launch as a final reject: nobody bought it).
pub async fn watch_for_liquidity(
    ws_url: String,
    pool: Address,
    weth_is_token0: bool,
    starting_weth_wei: u128,
    min_liq_wei: u128,
    ttl: Duration,
) -> bool {
    if starting_weth_wei >= min_liq_wei {
        return true;
    }
    let (tx, mut rx) = mpsc::channel::<SwapEvent>(1024);
    let feed = tokio::spawn(stream_pool_swaps(ws_url, pool, weth_is_token0, tx));
    let deadline = tokio::time::Instant::now() + ttl;
    let mut estimate = starting_weth_wei;
    let crossed = loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break false,
            ev = rx.recv() => match ev {
                Some(ev) => {
                    estimate = estimate_after_swap(estimate, &ev);
                    if estimate >= min_liq_wei {
                        break true;
                    }
                }
                None => break false, // feed task ended (e.g. bad pool address)
            },
        }
    };
    feed.abort();
    crossed
}

/// Pure step function: apply one swap's WETH delta to a running pool-balance
/// estimate. A buy sends WETH INTO the pool (in exchange for the meme
/// token); a sell pulls WETH OUT. Saturating both ways so a reconnect gap
/// that leaves the estimate temporarily wrong can't panic or wrap.
pub fn estimate_after_swap(estimate: u128, ev: &SwapEvent) -> u128 {
    if ev.is_buy {
        estimate.saturating_add(ev.weth_amount)
    } else {
        estimate.saturating_sub(ev.weth_amount)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buy(weth: u128) -> SwapEvent {
        SwapEvent {
            trader: "0xabc".into(),
            is_buy: true,
            weth_amount: weth,
            token_amount: 1,
            active_liquidity: 0,
            price_weth_per_token: 0.0,
            tx_hash: None,
        }
    }
    fn sell(weth: u128) -> SwapEvent {
        SwapEvent {
            trader: "0xabc".into(),
            is_buy: false,
            weth_amount: weth,
            token_amount: 1,
            active_liquidity: 0,
            price_weth_per_token: 0.0,
            tx_hash: None,
        }
    }

    #[test]
    fn buys_increase_the_estimate() {
        assert_eq!(estimate_after_swap(0, &buy(100)), 100);
        assert_eq!(estimate_after_swap(50, &buy(100)), 150);
    }

    #[test]
    fn sells_decrease_the_estimate() {
        assert_eq!(estimate_after_swap(150, &sell(100)), 50);
    }

    #[test]
    fn sells_saturate_at_zero_rather_than_underflow() {
        assert_eq!(estimate_after_swap(10, &sell(100)), 0);
    }

    #[test]
    fn buys_saturate_at_u128_max_rather_than_overflow() {
        assert_eq!(estimate_after_swap(u128::MAX, &buy(1)), u128::MAX);
    }
}
