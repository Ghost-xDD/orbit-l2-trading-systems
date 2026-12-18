//! Replay historical V4 trades through the warm-state sim without waiting for
//! new prod traffic.  Pulls `route_plan_json` from `leader_trades` and calls
//! `simulate_route_plan` against the current block — proves the onlyOwner +
//! msg.value fixes work on real plans without needing a fresh trade.
//!
//! Usage:
//!   cargo run --release -p core --bin resim_plan [--limit N] [--tx 0x...]
//!
//! Without flags: replays the 20 most recent V4 buys that have a route_plan_json.
//! --limit N: replay N most recent.
//! --tx 0xHASH: replay a specific transaction by tx_hash.

use alloy::{
    hex,
    primitives::{Address, U256},
};
use anyhow::{anyhow, Result};
use radar_core::{
    config::Config,
    detector::WETH,
    venues::{
        parse_pool_manager, route_plan::RoutePlanRecord, simulate_route_plan, PlanSimCfg,
        SimStateCache,
    },
};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cfg = Config::from_env()?;
    let rpc = if cfg.alchemy_rpc.contains("REPLACE") || cfg.alchemy_rpc.is_empty() {
        cfg.public_rpc.clone()
    } else {
        cfg.alchemy_rpc.clone()
    };

    let args: Vec<String> = std::env::args().collect();
    let mut limit: i64 = 20;
    let mut filter_tx: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" => {
                i += 1;
                limit = args
                    .get(i)
                    .ok_or_else(|| anyhow!("missing value for --limit"))?
                    .parse()?;
            }
            "--tx" => {
                i += 1;
                filter_tx = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("missing value for --tx"))?
                        .clone(),
                );
            }
            other => {
                eprintln!("unknown arg: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    // Derive swapper_owner from hot wallet key (same as watcher does).
    let key_bytes: [u8; 32] = hex::decode(cfg.hot_wallet_key.trim_start_matches("0x"))?
        .try_into()
        .map_err(|_| anyhow!("hot_wallet_key must be 32 bytes"))?;
    let wallet = alloy::signers::local::PrivateKeySigner::from_bytes(
        &alloy::primitives::FixedBytes::from(key_bytes),
    )?;
    let swapper_owner: Address = wallet.address();

    let pool_manager =
        parse_pool_manager(&cfg).ok_or_else(|| anyhow!("v4_pool_manager not configured"))?;
    let weth_address: Address = WETH.parse()?;

    let db_url = std::env::var("DATABASE_URL")
        .or_else(|_| std::env::var("DB_URL"))
        .map_err(|_| anyhow!("DATABASE_URL not set"))?;
    let pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&db_url)
        .await?;

    // Fetch rows: either a specific tx or the N most recent V4 buy plans.
    let rows: Vec<(String, serde_json::Value, f64)> = if let Some(ref tx) = filter_tx {
        sqlx::query_as(
            "SELECT tx_hash, route_plan_json, COALESCE(our_size_weth, leader_size_weth, 0.02) AS size_weth
             FROM leader_trades
             WHERE tx_hash = $1
               AND venue = 'v4'
               AND side = 'buy'
               AND route_plan_json IS NOT NULL",
        )
        .bind(tx)
        .fetch_all(&pg)
        .await?
    } else {
        sqlx::query_as(
            "SELECT tx_hash, route_plan_json, COALESCE(our_size_weth, leader_size_weth, 0.02) AS size_weth
             FROM leader_trades
             WHERE venue = 'v4'
               AND side = 'buy'
               AND route_plan_json IS NOT NULL
             ORDER BY created_at DESC
             LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&pg)
        .await?
    };

    if rows.is_empty() {
        println!("no matching V4 buy rows with route_plan_json found");
        return Ok(());
    }

    println!(
        "replaying {} trade(s) through warm-state sim (current block)…\n",
        rows.len()
    );

    let cache = Arc::new(SimStateCache::new());

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut errored = 0usize;

    for (tx_hash, plan_json, size_weth) in &rows {
        let record: RoutePlanRecord = match serde_json::from_value(plan_json.clone()) {
            Ok(r) => r,
            Err(e) => {
                println!("  {tx_hash}  SKIP  could not deserialize route_plan_json: {e}");
                errored += 1;
                continue;
            }
        };

        let amount_in_wei = (size_weth * 1e18) as u128;
        let sim_cfg = PlanSimCfg {
            pool_manager,
            weth_address,
            swapper_owner,
            require_sell_check: true,
            prefetch_timeout_ms: 8_000,
            fund_native_wei: amount_in_wei * 2,
        };

        let hop_summary: Vec<String> = record
            .plan
            .hops()
            .iter()
            .map(|h| format!("{:?}", h.venue))
            .collect();

        match simulate_route_plan(
            &record.plan,
            U256::from(amount_in_wei),
            &rpc,
            &sim_cfg,
            &cache,
        )
        .await
        {
            Ok(result) => {
                let status = if result.buy_ok { "PASS" } else { "FAIL" };
                println!(
                    "  {tx_hash}  {status}  buy_ok={}  sell_ok={}  haircut={}bps  \
                     tokens_out={}  prefetch={}µs  evm={}µs  block={}  hops=[{}]",
                    result.buy_ok,
                    result.sell_ok,
                    result.haircut_bps,
                    result.tokens_out,
                    result.prefetch_duration_us,
                    result.evm_duration_us,
                    result.sim_block,
                    hop_summary.join("→"),
                );
                if result.buy_ok {
                    passed += 1;
                } else {
                    failed += 1;
                }
            }
            Err(e) => {
                println!(
                    "  {tx_hash}  ERROR  hops=[{}]  err={e:#}",
                    hop_summary.join("→"),
                );
                errored += 1;
            }
        }
    }

    println!(
        "\n=== results: {} passed  {} failed  {} errored  (out of {}) ===",
        passed,
        failed,
        errored,
        rows.len()
    );
    if passed == rows.len() - errored {
        println!("hotfix verified: all simulated plans passed buy sim");
    } else if failed > 0 {
        println!("some plans still failing — check FAIL rows above");
    }

    Ok(())
}
