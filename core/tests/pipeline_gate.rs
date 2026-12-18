//! Fork-based acceptance test for the full safety gate (`pipeline::run_gate`).
//!
//! This exercises the REAL gate — RPC bytecode fetch, RPC liquidity snapshot,
//! and the revm honeypot simulation — against the live Robinhood Chain public
//! RPC, with NO 5-minute scoring sleeps (the timed loop lives in `run`, which is
//! deliberately factored apart from `run_gate`).
//!
//! Marked `#[ignore]` because it hits the network; run explicitly with:
//!   cargo test --test pipeline_gate -- --ignored --nocapture

use radar_core::{config::Config, pipeline::run_gate, safety::GateOutcome, types::TokenLaunch};

fn test_cfg() -> Config {
    Config {
        database_url: String::new(),
        alchemy_ws: String::new(),
        alchemy_rpc: "REPLACE".into(),
        sequencer_feed_ws: String::new(),
        public_rpc: "https://rpc.mainnet.chain.robinhood.com".into(),
        server_bind: String::new(),
        max_haircut_bps: 350,
        // LOW liquidity thresholds so a clean real pool passes the structural
        // check — the point of this test is that a sellable token clears the
        // full gate (sim + bytecode + liquidity), not the exact thresholds.
        min_liq_wei: 1,
        liquidity_watch_ttl_secs: 900,
        min_pool_supply_pct: 0,
        scout_size_wei: 20_000_000_000_000_000, // 0.02 WETH
        outcome_batch_max: 20,
        outcome_eval_timeout_secs: 10,
        outcome_max_eval_failures: 8,
        outcome_tracker_enabled: true,
        // Execution-phase config — irrelevant to the gate under test, set to
        // the same defaults as `config.rs`.
        exec_mode: "paper".into(),
        scout_entry_wei: 20_000_000_000_000_000,
        confirm_add_wei: 20_000_000_000_000_000,
        max_concurrent_positions: 4,
        max_total_at_risk_wei: 500_000_000_000_000_000,
        per_token_max_wei: 100_000_000_000_000_000,
        daily_loss_breaker_wei: 200_000_000_000_000_000,
        tp1_mult: 2.0,
        tp2_mult: 3.0,
        tp_sell_pct: 25,
        trailing_drawdown_pct: 25,
        stop_loss_pct: 40,
        max_hold_secs: 21_600,
        rug_resim_interval_secs: 30,
        exit_slippage_ladder_bps: vec![300, 1000, 2500, 10000],
        stuck_blocks: 20,
        paper_auto_entry: false,
        paper_auto_min_score: 70,
        entry_max_multiple: 10.0,
        entry_max_age_secs: 600,
        entry_max_buyers_per_min: 120.0,
        entry_min_mc_weth: 0.0,
        tp1_add_reinvest_pct: 0.0,
        tp1_add_max_entry_mult: 2.7,
        // Strategy select — irrelevant to the gate under test, set to the
        // same defaults as `config.rs`.
        strategy: "copytrade".into(),
        leader_ws_staleness_secs: 150,
        copy_leaders: String::new(),
        copy_safety_gate: true,
        scale_in_max_mult: 3.0,
        copy_shadow_revm: true,
        copy_extra_v3_factories: String::new(),
        copy_allow_factory_scan_fallback: true,
        v4_pool_manager: String::new(),
        // Executor config — irrelevant to the gate under test, set to the same
        // defaults as `config.rs`.
        hot_wallet_key: String::new(),
        swapper_address: String::new(),
        swapper_v4_address: String::new(),
        swapper_v2_address: String::new(),
        chain_id: 4663,
        max_slippage_bps: 2500,
        recon_tolerance_bps: 500,
        admin_token: String::new(),
        gmgn_api_key: String::new(),
    }
}

#[tokio::test]
#[ignore]
async fn manhood_gate_passes() {
    let launch = TokenLaunch {
        token_address: "0x0381c1050d2c03e26ec59206af13486af3a58ec2".into(),
        pool_address: "0x03e6b317f6ea6e4eb96b33ec760f07a8c767e875".into(),
        weth_is_token0: false,
        fee_tier: 10000,
        deployer: None,
        launch_block: 0,
    };
    let rpc = "https://rpc.mainnet.chain.robinhood.com";
    let outcome = run_gate(rpc, &test_cfg(), &launch, None).await.unwrap();
    eprintln!("MANHOOD outcome: {outcome:?}");
    let GateOutcome::Pass(v) = outcome else {
        panic!("expected MANHOOD to pass gate, got: {outcome:?}");
    };
    assert!(v.haircut_bps.unwrap() < 350);
}
