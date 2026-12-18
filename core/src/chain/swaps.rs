//! Live per-pool Uniswap V3 `Swap` decoding + subscription.
//!
//! This is the Phase 2 enrichment that feeds the scorer real trading activity.
//! In Phase 1 the `MetricsAccumulator` was never fed, so every live score was 0;
//! here we subscribe to a launched pool's `Swap` events, classify each as a buy
//! or sell of the meme token, and forward a decoded [`SwapEvent`].

use super::ws_provider;
use alloy::primitives::{b256, Address, B256, I256, U256};
use alloy::providers::Provider;
use alloy::rpc::types::{Filter, Log};
use anyhow::Result;
use futures_util::StreamExt;
use tokio::sync::mpsc;

/// keccak256("Swap(address,address,int256,int256,uint160,uint128,int24)") —
/// Uniswap V3 pool Swap event. Verified against Robinhood Chain (2026-07-12).
pub const SWAP_TOPIC0: B256 =
    b256!("c42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67");

/// A decoded pool swap, from the meme token's perspective.
#[derive(Debug, Clone)]
pub struct SwapEvent {
    /// The Swap `recipient` (topics[2]), lowercased. Best-effort trader identity:
    /// on a buy this receives the token; on a sell it receives WETH. NOTE: this
    /// is frequently a router/aggregator, not the end user — true trader
    /// attribution needs the tx originator, which M2's funding resolver recovers
    /// from `tx_hash` (see `funding`) rather than trusting this field.
    pub trader: String,
    /// True if the meme token left the pool (someone BOUGHT it).
    pub is_buy: bool,
    /// Absolute WETH amount moved, in wei (saturated into u128).
    pub weth_amount: u128,
    /// Absolute meme-token amount moved (saturated into u128).
    pub token_amount: u128,
    /// The pool's in-range `liquidity` (uint128) at this swap — used as a
    /// best-effort liquidity-trend proxy.
    pub active_liquidity: u128,
    /// The transaction hash this swap was emitted in (`0x…`, lowercased), when
    /// decoded from a real log. `None` for synthetically-constructed events
    /// (tests) and for the pure `classify_swap` path. M2's funding resolver
    /// uses it to recover the *true* tx originator (`eth_getTransactionByHash`)
    /// — the `trader` recipient above is frequently a router, not the buyer.
    pub tx_hash: Option<String>,
    /// Meme-token price, denominated in WETH, immediately after this swap —
    /// derived from the event's `sqrtPriceX96` via
    /// `chain::weth_price_from_sqrt_price_x96`. Used by `pipeline::run` to pin
    /// the launch-price baseline from the token's first observed swap (see
    /// `docs/TOFIX.md` #4 / `docs/STATUS.md` Next steps #1) — NOT used for
    /// scoring, which has no need for an absolute price.
    pub price_weth_per_token: f64,
}

fn u128_saturating(v: U256) -> u128 {
    u128::try_from(v).unwrap_or(u128::MAX)
}

/// Classify raw swap amounts into a [`SwapEvent`]. Pure and directly testable.
/// `amount0`/`amount1` are the signed pool deltas (positive = into the pool).
pub fn classify_swap(
    trader: Address,
    amount0: I256,
    amount1: I256,
    active_liquidity: u128,
    sqrt_price_x96: U256,
    weth_is_token0: bool,
) -> SwapEvent {
    let (weth_amt, token_amt) = if weth_is_token0 {
        (amount0, amount1)
    } else {
        (amount1, amount0)
    };
    // The meme token leaving the pool (negative delta) is a buy.
    let is_buy = token_amt.is_negative();
    SwapEvent {
        trader: format!("{trader:#x}"),
        is_buy,
        weth_amount: u128_saturating(weth_amt.unsigned_abs()),
        token_amount: u128_saturating(token_amt.unsigned_abs()),
        active_liquidity,
        price_weth_per_token: super::weth_price_from_sqrt_price_x96(sqrt_price_x96, weth_is_token0),
        // Set by `swap_from_log` (which has the originating log); the pure
        // classifier has no transaction context of its own.
        tx_hash: None,
    }
}

/// Decode a Uniswap V3 `Swap` log for a pool whose WETH ordering is known.
///
/// Event: `Swap(address indexed sender, address indexed recipient,
/// int256 amount0, int256 amount1, uint160 sqrtPriceX96, uint128 liquidity,
/// int24 tick)`. Non-indexed data is 5 words; we read amount0, amount1,
/// `sqrtPriceX96` (word index 2), and `liquidity` (word index 3).
pub fn swap_from_log(log: &Log, weth_is_token0: bool) -> Option<SwapEvent> {
    let topics = log.topics();
    if topics.len() < 3 || topics[0] != SWAP_TOPIC0 {
        return None;
    }
    let data = log.data().data.as_ref();
    if data.len() < 160 {
        return None;
    }
    let trader = Address::from_word(topics[2]);
    let amount0 = I256::from_raw(U256::from_be_slice(&data[0..32]));
    let amount1 = I256::from_raw(U256::from_be_slice(&data[32..64]));
    let sqrt_price_x96 = U256::from_be_slice(&data[64..96]);
    let active_liquidity = u128_saturating(U256::from_be_slice(&data[96..128]));
    let mut ev = classify_swap(
        trader,
        amount0,
        amount1,
        active_liquidity,
        sqrt_price_x96,
        weth_is_token0,
    );
    ev.tx_hash = log.transaction_hash.map(|h| format!("{h:#x}"));
    Some(ev)
}

/// Subscribe to `Swap` events for a single `pool` and forward decoded
/// [`SwapEvent`]s. Reconnects on drop; exits only when the receiver is gone.
///
/// Shares Phase 1 ingestion's known limitations (reconnect gap, fixed backoff,
/// no reorg handling — see `ingestion::stream_logs`). Scoped to one pool via a
/// topic0 + address filter so we only decode that launch's trades.
pub async fn stream_pool_swaps(
    ws_url: String,
    pool: Address,
    weth_is_token0: bool,
    tx: mpsc::Sender<SwapEvent>,
) -> Result<()> {
    loop {
        match ws_provider(&ws_url).await {
            Ok(provider) => {
                let filter = Filter::new().address(pool).event_signature(SWAP_TOPIC0);
                match provider.subscribe_logs(&filter).await {
                    Ok(sub) => {
                        let mut stream = sub.into_stream();
                        while let Some(log) = stream.next().await {
                            if let Some(ev) = swap_from_log(&log, weth_is_token0) {
                                if tx.send(ev).await.is_err() {
                                    return Ok(());
                                }
                            }
                        }
                        tracing::warn!(%pool, "swap stream ended; reconnecting");
                    }
                    Err(e) => tracing::error!(?e, %pool, "subscribe swaps failed"),
                }
            }
            Err(e) => tracing::error!(?e, %pool, "ws connect failed (swaps)"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}
