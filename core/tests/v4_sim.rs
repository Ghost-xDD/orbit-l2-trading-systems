//! Live fork acceptance for the V4 revm paper-sim path (2026-07-26 plan
//! Phase 2).
//!
//! Round-trips a small native-ETH buy/sell against the real, live-verified
//! reference pool from Phase 0 (`core/tests/v4_phase0.rs`,
//! `validation/test/RadarSwapperV4.t.sol`) — CARCAT/native ETH, `PoolId
//! 0x2c343fdc…cb03`, hook `0x3120…60cc` — and asserts the sim returns real
//! tokens_out and a finite haircut, i.e. it's priced by the real deployed
//! `RadarSwapperV4` contract + the real hook bytecode, not a guess.
//!
//! Marked `#[ignore]` because it hits the network; run explicitly with:
//!   cargo test --test v4_sim -- --ignored --nocapture

use radar_core::venues::pool_key::PoolKey;
use radar_core::venues::sim::{simulate_v4_round_trip, V4SimParams};

#[tokio::test]
#[ignore]
async fn carcat_v4_sim_round_trip_returns_real_tokens() {
    let rpc = "https://rpc.mainnet.chain.robinhood.com";
    let pool_manager = "0x8366a39cc670b4001a1121b8f6a443a643e40951"
        .parse()
        .unwrap();
    let key = PoolKey {
        currency0: "0x0000000000000000000000000000000000000000".into(),
        currency1: "0xf12d7850fdfacb3aef433b96a76774a62353cccc".into(),
        fee: 0,
        tick_spacing: 200,
        hooks: "0x31200554eca1eff6d130dbec7975afa1234b60cc".into(),
    };
    let amount_in_wei = 20_000_000_000_000_000u128; // 0.02 ETH, matches the forge fork test

    let out = simulate_v4_round_trip(V4SimParams {
        rpc_url: rpc.to_string(),
        pool_manager,
        key,
        amount_in_wei,
    })
    .await
    .expect("sim should run");

    eprintln!(
        "CARCAT v4 sim: tokens_out={} native_back={} haircut_bps={} buy_ok={} sell_ok={}",
        out.tokens_out, out.native_back, out.haircut_bps, out.buy_ok, out.sell_ok
    );
    assert!(out.buy_ok, "clean reference pool should be buyable");
    assert!(out.sell_ok, "clean reference pool should be sellable");
    assert!(
        !out.tokens_out.is_zero(),
        "buy must return a positive token amount"
    );
    assert!(
        !out.native_back.is_zero(),
        "sell must return real native ETH"
    );
    assert_ne!(
        out.haircut_bps,
        u64::MAX,
        "haircut must be finite for a clean pool"
    );
    // The forge fork test (`test_buy_then_sell_round_trip_native`) measured
    // this pool's round-trip haircut at ~2% (hook skim + slippage) for the
    // same 0.02 ETH size — this sim should land in the same ballpark.
    assert!(
        out.haircut_bps < 1_000,
        "haircut implausibly large for this reference pool"
    );
}
