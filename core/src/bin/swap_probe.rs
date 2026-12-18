//! Manual live probe of the swap-feed → metrics → scoring path.
//!
//! Subscribes to one pool's Uniswap V3 `Swap` events using the SAME production
//! code (`chain::swaps::stream_pool_swaps`), feeds them into a real
//! `MetricsAccumulator`, and prints the resulting `score_token` output. Use it
//! to confirm the live pipeline produces non-zero, swap-driven scores without
//! waiting for a fresh launch to both pass the gate and start trading.
//!
//! Usage:
//!   cargo run --bin swap_probe -- <pool> <weth_is_token0:true|false> [secs]
//!
//! Reads `ALCHEMY_WS` from the environment / `.env`.

use radar_core::{
    chain::swaps::stream_pool_swaps, config::Config, metrics::MetricsAccumulator,
    scoring::score_token,
};
use std::time::Duration;
use tokio::sync::mpsc;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // See `main.rs` for why this reads `RUST_LOG` via `try_from_default_env`
    // instead of a hardcoded literal (which silently ignored the env var).
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("warn,alloy_transport_ws=warn,alloy_pubsub=warn")
    });
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let cfg = Config::from_env()?;

    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: swap_probe <pool> <weth_is_token0:true|false> [secs]");
        std::process::exit(2);
    }
    let pool: alloy::primitives::Address = args[1].parse()?;
    let weth_is_token0: bool = args[2].parse()?;
    let secs: u64 = args.get(3).map(|s| s.parse()).transpose()?.unwrap_or(45);

    println!("probing pool {pool} for {secs}s (weth_is_token0={weth_is_token0})\n");

    let (tx, mut rx) = mpsc::channel(1024);
    tokio::spawn(stream_pool_swaps(
        cfg.alchemy_ws.clone(),
        pool,
        weth_is_token0,
        tx,
    ));

    let mut acc = MetricsAccumulator::new(now_secs());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    let mut count = 0u32;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            ev = rx.recv() => match ev {
                Some(ev) => {
                    count += 1;
                    if count <= 8 {
                        println!(
                            "swap #{count}: {} trader={} token_amt={} liq={} price_weth={:.10}",
                            if ev.is_buy { "BUY " } else { "SELL" },
                            ev.trader, ev.token_amount, ev.active_liquidity, ev.price_weth_per_token
                        );
                    }
                    acc.record_swap(&ev, now_secs());
                }
                None => { eprintln!("feed closed"); break; }
            }
        }
    }

    // No gate ran in this probe, so supply-in-pool is genuinely unknown (None).
    let m = acc.snapshot(now_secs(), None);
    let s = score_token(&m);
    println!("\n=== after {secs}s: {count} swaps observed ===");
    println!(
        "score={}  unique_buyers={}  buys/sells={}/{}  top10={:.1}%",
        s.score, m.unique_buyers, m.buy_count, m.sell_count, m.top10_pct
    );
    println!("explanation: {}", s.explanation);
    Ok(())
}
