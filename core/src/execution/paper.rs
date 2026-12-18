//! Paper-mode fill engine (Milestone 1, Task 1.1).
//!
//! A paper "fill" is priced by the existing revm `simulate_round_trip` against
//! forked *live* state — so it carries the real pool fee and real price impact,
//! not mid-price optimism. This is what makes the forward paper burn-in (the
//! backtest replacement) trustworthy: a simulated fill costs what a real one
//! would have.
//!
//! * **Buy** — sim a buy of `weth_in_wei`; the fill's tokens are exactly the
//!   sim's `tokens_out` (real buy-side impact baked in).
//! * **Sell** — the reference `Swapper` harness only does buy-then-sell-all, so
//!   it can't be parametrized by an arbitrary token amount. We instead price a
//!   sell of `tokens_to_sell` at the pool's *current* mark (`slot0`) discounted
//!   by the round-trip haircut from a scout-sized reference sim (fee + impact).
//!   This is an approximation — impact isn't linear in size — but it is honest
//!   about cost and never invents mid-price proceeds. The real, size-exact
//!   sell path is M3's on-chain executor. If the reference sim says the token
//!   can't be sold (honeypot / sell revert), the fill is `ok=false` with zero
//!   proceeds, which the manager treats as a rug.
//!
//! UNITS: fills are WETH-denominated `f64` (ether), matching the `Position`
//! convention; token amounts are whole tokens (assumes 18 decimals, same as
//! the rest of the pipeline — see `chain::weth_price_from_sqrt_price_x96`).

use crate::chain;
use crate::config::Config;
use crate::safety::simulate::{simulate_round_trip, SimParams};
use crate::venues::pool_key::PoolKey;
use alloy::primitives::{Address, U256};
use anyhow::Result;

/// The result of a (simulated) fill.
#[derive(Debug, Clone)]
pub struct Fill {
    /// Tokens received (buy) or sold (sell), whole units.
    pub tokens: f64,
    /// WETH spent (buy) or received (sell), ether units.
    pub weth: f64,
    /// Effective fill price (WETH per token).
    pub price_weth_per_token: f64,
    /// Round-trip haircut the sim reported (bps); `u64::MAX` means the sim
    /// flagged the token as unsellable/honeypot.
    pub haircut_bps: u64,
    /// False when the sim says the trade can't be done (honeypot / sell revert)
    /// — the manager reads this as a rug signal for sells.
    pub ok: bool,
    /// On-chain transaction hash (M3 live fills only; always `None` for a
    /// simulated paper fill — there is no real transaction to point to).
    pub tx_hash: Option<String>,
    /// Real gas cost paid, in WETH (M3 live fills only; always `None` for a
    /// simulated paper fill, which has no gas cost).
    pub gas_weth: Option<f64>,
}

const WEI_PER_ETHER: f64 = 1e18;

/// Smallest whole-token fill treated as real, rather than as evidence the sim
/// was pointed at the wrong pool.
///
/// `haircut_bps` cannot catch this on its own: a round trip through the *wrong*
/// pool is still internally consistent, so it reports a healthy cost. Paper
/// position #789 took 3.05e-11 tokens for 0.0156 WETH at 249 bps — every
/// individual signal looked fine, and only the absolute size was absurd
/// (`docs/BUGS.md` #10).
///
/// This is a sanity bound, not a sizing rule. At scout size, a fill below this
/// implies a token priced above ~10,000 WETH per unit, which no 18-decimal
/// token on this chain approaches; genuine memecoin fills land many orders of
/// magnitude above it.
pub(crate) const MIN_FILL_TOKENS: f64 = 1e-6;

/// U256 base-unit amount (18 decimals) → whole units as `f64`. Precision is
/// ~15-16 significant digits (see the `chain` module's precision note); fine
/// for paper accounting.
fn base_units_to_whole(v: U256) -> f64 {
    v.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETHER
}

/// Whether a simulated buy round trip should be treated as a real fill worth
/// opening a position on. Shared by the V3 and V4 buy sims (and the V4 gate
/// fill conversion) so the rule can't drift, and pulled out so it is
/// testable without an RPC.
pub(crate) fn buy_fill_is_actionable(
    buy_ok: bool,
    sell_ok: bool,
    haircut_bps: u64,
    tokens: f64,
) -> bool {
    buy_ok && sell_ok && haircut_bps != u64::MAX && tokens >= MIN_FILL_TOKENS
}

/// Simulate a paper BUY of `weth_in_wei`. `tokens` is the sim's real
/// `tokens_out`; `ok` requires a clean round trip (so we never open a paper
/// position on a token that already fails the honeypot sim at this size).
pub async fn simulate_paper_buy(
    rpc: &str,
    pool: Address,
    token: Address,
    weth: Address,
    weth_is_token0: bool,
    weth_in_wei: u128,
) -> Result<Fill> {
    let sim = simulate_round_trip(SimParams {
        rpc_url: rpc.to_string(),
        pool,
        token,
        weth,
        weth_is_token0,
        weth_in_wei,
    })
    .await?;
    let tokens = base_units_to_whole(sim.tokens_out);
    let weth_in = weth_in_wei as f64 / WEI_PER_ETHER;
    let ok = buy_fill_is_actionable(sim.buy_ok, sim.sell_ok, sim.haircut_bps, tokens);
    let price = if tokens > 0.0 { weth_in / tokens } else { 0.0 };
    Ok(Fill {
        tokens,
        weth: weth_in,
        price_weth_per_token: price,
        haircut_bps: sim.haircut_bps,
        ok,
        tx_hash: None,
        gas_weth: None,
    })
}

/// Simulate a paper SELL of `tokens_to_sell`. Priced at the current pool mark
/// discounted by a scout-sized reference round-trip haircut (see module docs).
pub async fn simulate_paper_sell(
    rpc: &str,
    cfg: &Config,
    pool: Address,
    token: Address,
    weth: Address,
    weth_is_token0: bool,
    tokens_to_sell: f64,
) -> Result<Fill> {
    let mark = chain::pool_price_weth_per_token(rpc, pool, weth_is_token0).await?;
    let sim = simulate_round_trip(SimParams {
        rpc_url: rpc.to_string(),
        pool,
        token,
        weth,
        weth_is_token0,
        weth_in_wei: cfg.scout_size_wei,
    })
    .await?;
    let ok = sim.sell_ok && sim.haircut_bps != u64::MAX;
    // Apply the round-trip haircut as the sell-side cost proxy; a fully-blocked
    // sell (MAX) discounts to zero proceeds.
    let net_frac = if sim.haircut_bps == u64::MAX {
        0.0
    } else {
        (1.0 - sim.haircut_bps as f64 / 10_000.0).max(0.0)
    };
    let weth_out = if ok {
        tokens_to_sell * mark * net_frac
    } else {
        0.0
    };
    let price = if tokens_to_sell > 0.0 {
        weth_out / tokens_to_sell
    } else {
        0.0
    };
    Ok(Fill {
        tokens: tokens_to_sell,
        weth: weth_out,
        price_weth_per_token: price,
        haircut_bps: sim.haircut_bps,
        ok,
        tx_hash: None,
        gas_weth: None,
    })
}

/// Refuse to price a V4 pool that doesn't trade the token the caller asked
/// about. An `Err` rather than a silent zero fill: a caller reaching here with
/// a mismatched pair has a resolution bug, and every V4 caller already treats
/// an `Err` as "don't open/close anything this tick".
fn ensure_key_trades_token(key: &PoolKey, token: Address) -> Result<()> {
    if key.contains(token) {
        return Ok(());
    }
    anyhow::bail!(
        "refusing to simulate: pool ({} / {}) does not trade {token:#x}",
        key.currency0,
        key.currency1
    )
}

/// Simulate a V4 paper BUY of `weth_in_wei` (2026-07-26 plan Phase 2's
/// paper-positions slice — see `execution::v4_paper`). Same shape/contract
/// as [`simulate_paper_buy`], but priced via
/// `venues::sim::simulate_v4_round_trip`'s real `RadarSwapperV4` fork sim
/// instead of the V3 honeypot harness. `ok` requires a clean round trip
/// (the sim also sells everything back), same "never open a position that
/// already fails its own exit sim" discipline as the V3 path. Scoped to
/// single-hop native-ETH-quoted `key`s (that sim's own scope) — callers
/// must not call this for anything else.
///
/// `token` is the asset the caller believes it is buying, and is checked
/// against `key` before anything else runs. Without it this function could not
/// tell whether `key` had anything to do with its own caller's intent: it took
/// a `PoolKey`, simulated whatever that key described, and returned a
/// confident-looking `Fill` for an entirely different asset. That is how
/// position #789 came to hold dust of a token it never named
/// (`docs/BUGS.md` #10).
pub async fn simulate_paper_buy_v4(
    rpc: &str,
    pool_manager: Address,
    key: &PoolKey,
    token: Address,
    weth_in_wei: u128,
) -> Result<Fill> {
    ensure_key_trades_token(key, token)?;
    let sim = crate::venues::sim::simulate_v4_round_trip(crate::venues::sim::V4SimParams {
        rpc_url: rpc.to_string(),
        pool_manager,
        key: key.clone(),
        amount_in_wei: weth_in_wei,
    })
    .await?;
    let tokens = base_units_to_whole(sim.tokens_out);
    let weth_in = weth_in_wei as f64 / WEI_PER_ETHER;
    let ok = buy_fill_is_actionable(sim.buy_ok, sim.sell_ok, sim.haircut_bps, tokens);
    let price = if tokens > 0.0 { weth_in / tokens } else { 0.0 };
    Ok(Fill {
        tokens,
        weth: weth_in,
        price_weth_per_token: price,
        haircut_bps: sim.haircut_bps,
        ok,
        tx_hash: None,
        gas_weth: None,
    })
}

/// Simulate a V4 paper SELL of `tokens_to_sell` — mirrors
/// [`simulate_paper_sell`]'s "current mark discounted by a scout-sized
/// reference round-trip haircut" approximation exactly, just priced via the
/// V4 `slot0` mark (`venues::pool_key::read_slot0`) and the V4 round-trip
/// sim instead of their V3 equivalents.
pub async fn simulate_paper_sell_v4(
    rpc: &str,
    cfg: &Config,
    pool_manager: Address,
    pool_id: alloy::primitives::B256,
    key: &PoolKey,
    token: Address,
    tokens_to_sell: f64,
) -> Result<Fill> {
    ensure_key_trades_token(key, token)?;
    let weth_is_currency0 = key.weth_is_currency0().ok_or_else(|| {
        anyhow::anyhow!(
            "pool {} is not native/WETH-quoted on either side",
            key.currency0
        )
    })?;
    let slot0 = crate::venues::pool_key::read_slot0(rpc, pool_manager, pool_id).await?;
    let mark = chain::weth_price_from_sqrt_price_x96(slot0.sqrt_price_x96, weth_is_currency0);

    let sim = crate::venues::sim::simulate_v4_round_trip(crate::venues::sim::V4SimParams {
        rpc_url: rpc.to_string(),
        pool_manager,
        key: key.clone(),
        amount_in_wei: cfg.scout_size_wei,
    })
    .await?;
    let ok = sim.sell_ok && sim.haircut_bps != u64::MAX;
    let net_frac = if sim.haircut_bps == u64::MAX {
        0.0
    } else {
        (1.0 - sim.haircut_bps as f64 / 10_000.0).max(0.0)
    };
    let weth_out = if ok {
        tokens_to_sell * mark * net_frac
    } else {
        0.0
    };
    let price = if tokens_to_sell > 0.0 {
        weth_out / tokens_to_sell
    } else {
        0.0
    };
    Ok(Fill {
        tokens: tokens_to_sell,
        weth: weth_out,
        price_weth_per_token: price,
        haircut_bps: sim.haircut_bps,
        ok,
        tx_hash: None,
        gas_weth: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(currency0: &str, currency1: &str) -> PoolKey {
        PoolKey {
            currency0: currency0.to_string(),
            currency1: currency1.to_string(),
            fee: 0,
            tick_spacing: 200,
            hooks: "0x0000000000000000000000000000000000000000".to_string(),
        }
    }

    const NATIVE: &str = "0x0000000000000000000000000000000000000000";
    const TOKEN: &str = "0x3970a2909efc8e2e1251de8a4f62d71638ba1e18";
    const OTHER: &str = "0x5fc5360d0400a0fd4f2af552add042d716f1d168";

    #[test]
    fn accepts_a_pool_that_trades_the_requested_token() {
        let token: Address = TOKEN.parse().unwrap();
        assert!(ensure_key_trades_token(&key(NATIVE, TOKEN), token).is_ok());
        assert!(ensure_key_trades_token(&key(TOKEN, NATIVE), token).is_ok());
    }

    /// Position #789's exact pairing: the resolved pool was native/`0x5fc5…`
    /// while the position claimed to hold `0x3970…` (`docs/BUGS.md` #10).
    #[test]
    fn rejects_the_pool_that_produced_position_789() {
        let token: Address = TOKEN.parse().unwrap();
        let err = ensure_key_trades_token(&key(NATIVE, OTHER), token)
            .expect_err("a pool that doesn't trade the token must not be priced");
        assert!(err.to_string().contains("does not trade"), "got: {err}");
    }

    /// #789's actual numbers: a round trip that succeeded on both legs at a
    /// perfectly ordinary 249 bps haircut, returning 3.05e-11 tokens. Every
    /// signal except the absolute size looked healthy, which is why it opened.
    #[test]
    fn rejects_position_789s_dust_despite_a_healthy_round_trip() {
        assert!(!buy_fill_is_actionable(true, true, 249, 3.0491579e-11));
    }

    #[test]
    fn accepts_an_ordinary_fill() {
        assert!(buy_fill_is_actionable(true, true, 249, 68_610.597));
        // The floor must not reject genuine fractional holdings of real assets.
        assert!(buy_fill_is_actionable(true, true, 249, 0.25));
    }

    #[test]
    fn still_rejects_the_cases_it_always_did() {
        assert!(
            !buy_fill_is_actionable(false, true, 249, 1_000.0),
            "failed buy leg"
        );
        assert!(
            !buy_fill_is_actionable(true, false, 249, 1_000.0),
            "failed sell leg"
        );
        assert!(
            !buy_fill_is_actionable(true, true, u64::MAX, 1_000.0),
            "honeypot haircut"
        );
    }
}
