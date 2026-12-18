//! Two-layer fill-quality shadow measurement (the plan's "Shadow
//! measurement" section).
//!
//! Layer B: a cheap mark-price read compared to the leader's decoded fill
//! price — runs on EVERY observed trade (dust-filtered noise excepted),
//! making it the continuous "how far behind is our WS feed" latency
//! monitor. This is NOT a green light: a wide mark spread just means the
//! price moved, not that WE could actually get that price (no curve-impact
//! or tax/haircut information at all).
//!
//! Layer A: a real revm round-trip sim at OUR size (not the leader's) —
//! reuses `execution::paper::simulate_paper_buy` exactly, so the shadow
//! number and a real `copy_enter` fill are apples-to-apples. Only runs on
//! actionable candidates (dust + MC filters already passed), bounding its
//! RPC/CPU cost to the roster's real trade volume — see the plan's Layer A
//! section for why this is safe unlike the historical gate-sim CU problem.

use crate::execution::paper;
use crate::store::Store;
use crate::types::{NewLeaderTrade, TokenLaunch};
use alloy::primitives::Address;

/// Absolute slippage above this is almost certainly a dust-price or unit
/// mismatch (leader fill near zero, mark in a different scale), not a real
/// market gap. Storing it poisons every `avg(slippage_bps)` / dashboard mean
/// — prod had a row at ~8.5e15 bps that flipped a session diagnosis.
const MAX_SANE_SLIPPAGE_BPS: f64 = 100_000.0; // 1000%

/// Sims encode "unsellable / round-trip failed" as [`u64::MAX`]. The
/// `leader_trades.haircut_bps` column is `integer` (`i32`), and the old
/// write path did `.min(i32::MAX as u64) as i32`, which turned that
/// sentinel into `2147483647` and poisoned every average. Persist `None`
/// instead — the row's `gate_reason` / `plan_sim_sell_ok` already names
/// the failure. Values above 100_000 bps (1000%) are treated the same way
/// (not representable as a meaningful haircut for gating either).
pub fn haircut_bps_for_db(haircut_bps: u64) -> Option<i32> {
    if haircut_bps == u64::MAX || haircut_bps > 100_000 {
        return None;
    }
    i32::try_from(haircut_bps).ok()
}

/// Layer B slippage, in bps: positive means our mark is ABOVE the leader's
/// fill (we'd have paid more / received less than they did); negative means
/// below. `None` when `leader_price_weth` is non-positive (nothing to
/// compare against), or when the ratio is absurd (see
/// [`MAX_SANE_SLIPPAGE_BPS`]).
pub fn slippage_bps(leader_price_weth: f64, our_mark_price_weth: f64) -> Option<f64> {
    if leader_price_weth <= 0.0 {
        return None;
    }
    let bps = (our_mark_price_weth - leader_price_weth) / leader_price_weth * 10_000.0;
    if !bps.is_finite() || bps.abs() > MAX_SANE_SLIPPAGE_BPS {
        return None;
    }
    Some(bps)
}

pub struct BMark {
    pub our_mark_price_weth: Option<f64>,
    pub slippage_bps: Option<f64>,
}

/// Read Layer B for one observed trade. Never fails the caller — an RPC
/// error just means no mark this time (logged and swallowed); the caller
/// still logs the leader's own fill price and moves on.
pub async fn layer_b_mark(
    rpc: &str,
    pool: Address,
    weth_is_token0: bool,
    leader_price_weth: f64,
) -> BMark {
    match crate::chain::pool_price_weth_per_token(rpc, pool, weth_is_token0).await {
        Ok(mark) if mark > 0.0 => BMark {
            our_mark_price_weth: Some(mark),
            slippage_bps: slippage_bps(leader_price_weth, mark),
        },
        Ok(_) => BMark {
            our_mark_price_weth: None,
            slippage_bps: None,
        },
        Err(e) => {
            tracing::debug!(?e, "layer B mark read failed; logging without it");
            BMark {
                our_mark_price_weth: None,
                slippage_bps: None,
            }
        }
    }
}

pub struct ALayer {
    pub our_revm_price_weth: Option<f64>,
    pub haircut_bps: Option<i32>,
}

/// Layer A: a real revm round-trip sim at `weth_in_wei` (our own copy size).
/// Reuses the exact fill engine `copy_enter` itself calls, so this doubles as
/// a dry-run of what `copy_enter` is about to do — the only difference from
/// a real fill is that this result is discarded (logged, not opened).
pub async fn layer_a_sim(rpc: &str, launch: &TokenLaunch, weth_in_wei: u128) -> ALayer {
    let parsed = (
        launch.pool_address.parse::<Address>(),
        launch.token_address.parse::<Address>(),
        crate::detector::WETH.parse::<Address>(),
    );
    let (Ok(pool), Ok(token), Ok(weth)) = parsed else {
        return ALayer {
            our_revm_price_weth: None,
            haircut_bps: None,
        };
    };
    match paper::simulate_paper_buy(rpc, pool, token, weth, launch.weth_is_token0, weth_in_wei)
        .await
    {
        Ok(fill) => ALayer {
            our_revm_price_weth: Some(fill.price_weth_per_token),
            haircut_bps: haircut_bps_for_db(fill.haircut_bps),
        },
        Err(e) => {
            tracing::debug!(?e, "layer A sim failed; logging without it");
            ALayer {
                our_revm_price_weth: None,
                haircut_bps: None,
            }
        }
    }
}

/// Persist one fill-quality record. Best-effort — a logging failure must
/// never abort the real copy/mirror path it's observing.
pub async fn log_trade(store: &Store, trade: NewLeaderTrade) {
    if let Err(e) = store.record_leader_trade(&trade).await {
        tracing::warn!(
            ?e,
            "failed to persist leader_trades shadow record (non-fatal)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slippage_bps_pure() {
        // Our mark is 10% above the leader's fill -> +1000bps.
        assert!((slippage_bps(1.0, 1.1).unwrap() - 1000.0).abs() < 1e-6);
        // Our mark is 10% below -> -1000bps.
        assert!((slippage_bps(1.0, 0.9).unwrap() - (-1000.0)).abs() < 1e-6);
    }

    #[test]
    fn slippage_bps_none_on_nonpositive_leader_price() {
        assert_eq!(slippage_bps(0.0, 1.0), None);
        assert_eq!(slippage_bps(-1.0, 1.0), None);
    }

    #[test]
    fn slippage_bps_none_on_absurd_ratio() {
        // Dust leader fill vs a normal mark → astronomical bps; refuse to store.
        assert_eq!(slippage_bps(1e-18, 1e-12), None);
        // Exactly at the ceiling is still accepted; just over is not.
        let at_ceiling = 1.0 + MAX_SANE_SLIPPAGE_BPS / 10_000.0;
        assert!(slippage_bps(1.0, at_ceiling).is_some());
        assert_eq!(slippage_bps(1.0, at_ceiling * 1.01), None);
    }

    #[test]
    fn haircut_bps_for_db_drops_unsellable_sentinel() {
        assert_eq!(haircut_bps_for_db(u64::MAX), None);
        assert_eq!(haircut_bps_for_db(100_001), None);
        assert_eq!(haircut_bps_for_db(0), Some(0));
        assert_eq!(haircut_bps_for_db(350), Some(350));
        assert_eq!(haircut_bps_for_db(10_000), Some(10_000));
    }
}
