//! Manual gate-check tool: run the full safety gate against a single already-known
//! token/pool on the live chain, printing the verdict. Useful for spot-checking a
//! token seen elsewhere (e.g. on X) without waiting for it to be detected live.
//!
//! Usage:
//!   cargo run --bin gate_check -- <token> <pool> <weth_is_token0> [fee_tier] [launch_block]
//!
//! `launch_block` is optional but strongly recommended for any token that's
//! already been trading a while: `pool_supply_pct` only ever *decreases*
//! after launch (buys pull tokens out of the pool), so a `latest` read
//! systematically understates the team's launch-time allocation — e.g. a
//! token launched with ~100% of supply in the pool can show 13% a day later
//! purely from organic buying. Pass the block `PoolCreated` fired in (visible
//! on the explorer) to reconstruct the real launch-time value instead.
//!
//! Reads RPC + gate thresholds from the environment / `.env` (same as the core).
//! Resolve the pool with the Uniswap V3 factory `getPool(token, WETH, fee)`.

use radar_core::{
    chain, config::Config, pipeline::run_gate, safety::GateOutcome, types::TokenLaunch,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // See `main.rs` for why this reads `RUST_LOG` via `try_from_default_env`
    // instead of a hardcoded literal (which silently ignored the env var).
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("info,alloy_transport_ws=warn,alloy_pubsub=warn")
    });
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let cfg = Config::from_env()?;
    let rpc = if cfg.alchemy_rpc.contains("REPLACE") || cfg.alchemy_rpc.is_empty() {
        cfg.public_rpc.clone()
    } else {
        cfg.alchemy_rpc.clone()
    };

    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!(
            "usage: gate_check <token> <pool> <weth_is_token0:true|false> [fee_tier] [launch_block]"
        );
        std::process::exit(2);
    }
    let token = args[1].to_lowercase();
    let pool = args[2].to_lowercase();
    let weth_is_token0: bool = args[3].parse()?;
    let fee_tier: u32 = args.get(4).map(|s| s.parse()).transpose()?.unwrap_or(10000);
    let launch_block: Option<u64> = args.get(5).map(|s| s.parse()).transpose()?;

    let launch = TokenLaunch {
        token_address: token.clone(),
        pool_address: pool.clone(),
        weth_is_token0,
        fee_tier,
        deployer: None,
        launch_block: launch_block.unwrap_or(0),
    };

    println!("=== gate_check ===");
    println!("token={token}");
    println!("pool={pool}  weth_is_token0={weth_is_token0}  fee={fee_tier}");
    println!(
        "config: scout_size_wei={} min_liq_wei={} max_haircut_bps={} min_pool_supply_pct={}",
        cfg.scout_size_wei, cfg.min_liq_wei, cfg.max_haircut_bps, cfg.min_pool_supply_pct
    );
    println!(
        "watch: min_liq_wei={} liquidity_watch_ttl_secs={}",
        cfg.min_liq_wei, cfg.liquidity_watch_ttl_secs
    );

    let token_addr = token.parse()?;
    let pool_addr = pool.parse()?;
    let pinned_supply_pct = match launch_block {
        Some(b) => {
            let pct = chain::pool_token_supply_pct_at_block(&rpc, token_addr, pool_addr, b).await?;
            println!("pinned launch-time supply_pct (at block {b}) = {pct}%");
            Some(pct)
        }
        None => {
            println!(
                "no launch_block given — using a LIVE (latest) supply_pct read, which \
                 understates the launch-time allocation for any token that's already \
                 traded. Pass launch_block for an accurate reading."
            );
            None
        }
    };

    match run_gate(&rpc, &cfg, &launch, pinned_supply_pct).await? {
        GateOutcome::Pass(v) => println!(
            "VERDICT: PASS haircut_bps={:?} pool_supply_pct={:?}",
            v.haircut_bps, v.pool_supply_pct
        ),
        GateOutcome::Reject(v) => println!(
            "VERDICT: REJECT reject_reason={:?} pool_supply_pct={:?}",
            v.reject_reason, v.pool_supply_pct
        ),
        GateOutcome::Pending {
            pool_weth_wei,
            pool_supply_pct,
            ..
        } => println!(
            "VERDICT: PENDING pool_weth_wei={pool_weth_wei} pool_supply_pct={pool_supply_pct:?} \
             (below min_liq_wei={}; would be watched live for {}s, not rejected)",
            cfg.min_liq_wei, cfg.liquidity_watch_ttl_secs
        ),
    }
    Ok(())
}
