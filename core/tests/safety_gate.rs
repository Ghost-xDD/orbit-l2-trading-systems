//! Fork-based acceptance tests for the revm honeypot simulation.
//!
//! These require network access to Robinhood Chain's public RPC, so they are
//! marked `#[ignore]` and only run on demand:
//!
//! ```bash
//! cd core && PUBLIC_RPC=https://rpc.mainnet.chain.robinhood.com \
//!   cargo test --test safety_gate -- --ignored --nocapture
//! ```

use radar_core::safety::simulate::{simulate_round_trip, SimParams};

fn params(pool: &str, token: &str, weth_is_token0: bool) -> SimParams {
    SimParams {
        rpc_url: std::env::var("PUBLIC_RPC")
            .unwrap_or("https://rpc.mainnet.chain.robinhood.com".into()),
        pool: pool.parse().unwrap(),
        token: token.parse().unwrap(),
        weth: "0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73"
            .parse()
            .unwrap(),
        weth_is_token0,
        weth_in_wei: 20_000_000_000_000_000, // 0.02
    }
}

#[tokio::test]
#[ignore]
async fn manhood_round_trip_is_clean() {
    let out = simulate_round_trip(params(
        "0x03e6B317F6ea6e4EB96b33eC760F07a8c767e875",
        "0x0381c1050D2c03E26ec59206Af13486AF3A58ec2",
        false, // WETH is token1 for MANHOOD
    ))
    .await
    .unwrap();
    println!(
        "MANHOOD buy_ok={} transfer_ok={} sell_ok={} tokens_out={} weth_back={} haircut_bps={}",
        out.buy_ok, out.transfer_ok, out.sell_ok, out.tokens_out, out.weth_back, out.haircut_bps
    );
    assert!(out.buy_ok && out.transfer_ok && out.sell_ok);
    assert!(
        out.haircut_bps < 350,
        "haircut {} too high",
        out.haircut_bps
    );
}

#[tokio::test]
#[ignore]
async fn vibecat_round_trip_is_clean() {
    let out = simulate_round_trip(params(
        "0x2D71816d8C5017524051f9b7ccf4ED0eaE620383",
        "0x2355431b83B1A8E40172D099d90243D8D666b56B",
        true, // WETH is token0 for VIBECAT
    ))
    .await
    .unwrap();
    println!(
        "VIBECAT buy_ok={} transfer_ok={} sell_ok={} tokens_out={} weth_back={} haircut_bps={}",
        out.buy_ok, out.transfer_ok, out.sell_ok, out.tokens_out, out.weth_back, out.haircut_bps
    );
    assert!(out.buy_ok && out.transfer_ok && out.sell_ok);
    assert!(out.haircut_bps < 350);
}
