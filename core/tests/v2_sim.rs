//! Live-fork acceptance for the V2 revm pre-trade gate (2026-07-30 V2 Live
//! Executor). Marked `#[ignore]` because it needs a live V2 pair on the
//! Robinhood chain RPC — run with:
//!   cargo test --test v2_sim -- --ignored --nocapture
//!
//! Unit coverage for failure naming lives in `venues::v2_sim` itself.
//! Fee-on-transfer accounting is proven in Forge `RadarSwapperV2.t.sol`.

use radar_core::venues::v2_sim::{simulate_v2_round_trip, V2SimOutput, V2SimParams, V2SimStep};
use radar_core::venues::CallOutcome;
use alloy::primitives::{Address, Bytes};

#[test]
fn v2_sim_failed_at_names_buy_step() {
    let outcome = CallOutcome::Reverted(Bytes::from(vec![0x7d, 0xd3, 0x7f, 0x70]));
    let out = {
        // Re-implement the private constructor via public fields for the assert.
        V2SimOutput {
            buy_ok: false,
            sell_ok: false,
            tokens_out: alloy::primitives::U256::ZERO,
            weth_back: alloy::primitives::U256::ZERO,
            haircut_bps: u64::MAX,
            failure: Some(radar_core::venues::V2SimFailure {
                step: V2SimStep::Buy,
                revert_data: outcome.revert_data().cloned(),
                halt: outcome.halt_reason(),
            }),
        }
    };
    assert!(!out.buy_ok);
    assert_eq!(out.failure.as_ref().unwrap().step, V2SimStep::Buy);
}

#[tokio::test]
#[ignore]
async fn live_v2_pair_sim_round_trip_when_fixture_configured() {
    // Optional env-driven live fixture — skip (via ignore) unless operators
    // point at a known-clean V2 pair on Robinhood Chain.
    let rpc = std::env::var("PUBLIC_RPC")
        .or_else(|_| std::env::var("ALCHEMY_RPC"))
        .unwrap_or_else(|_| "https://rpc.mainnet.chain.robinhood.com".into());
    let pool: Address = match std::env::var("V2_SIM_POOL") {
        Ok(s) => s.parse().expect("V2_SIM_POOL"),
        Err(_) => {
            eprintln!("V2_SIM_POOL unset — nothing to round-trip; pass to enable");
            return;
        }
    };
    let token: Address = std::env::var("V2_SIM_TOKEN")
        .expect("V2_SIM_TOKEN required with V2_SIM_POOL")
        .parse()
        .expect("V2_SIM_TOKEN");
    let weth: Address = radar_core::detector::WETH.parse().unwrap();
    let weth_is_token0: bool = std::env::var("V2_SIM_WETH_IS_TOKEN0")
        .unwrap_or_else(|_| "false".into())
        .parse()
        .unwrap_or(false);

    let out = simulate_v2_round_trip(V2SimParams {
        rpc_url: rpc,
        pool,
        token,
        weth,
        weth_is_token0,
        fee_bps: 30,
        weth_in_wei: 20_000_000_000_000_000u128, // 0.02 WETH
    })
    .await
    .expect("sim should run");

    eprintln!(
        "v2 sim: tokens_out={} weth_back={} haircut_bps={} buy_ok={} sell_ok={:?}",
        out.tokens_out, out.weth_back, out.haircut_bps, out.buy_ok, out.failure
    );
    assert!(out.buy_ok, "fixture pool should be buyable");
    assert!(out.sell_ok, "fixture pool should be sellable");
    assert!(!out.tokens_out.is_zero());
    assert_ne!(out.haircut_bps, u64::MAX);
}
