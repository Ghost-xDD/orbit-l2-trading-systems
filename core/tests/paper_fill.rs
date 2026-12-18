//! Live fork acceptance for the paper fill engine (M1 Task 1.1).
//!
//! Buys the known-clean MANHOOD fixture pool for a scout-sized amount against
//! live Robinhood Chain state and asserts the fill carries real tokens_out and
//! a real (finite) haircut — i.e. it's priced by the sim, not by mid-price
//! fantasy.
//!
//! Marked `#[ignore]` because it hits the network; run explicitly with:
//!   cargo test --test paper_fill -- --ignored --nocapture

use radar_core::detector::WETH;
use radar_core::execution::paper::simulate_paper_buy;

#[tokio::test]
#[ignore]
async fn manhood_paper_buy_returns_real_tokens() {
    let rpc = "https://rpc.mainnet.chain.robinhood.com";
    let pool = "0x03e6b317f6ea6e4eb96b33ec760f07a8c767e875"
        .parse()
        .unwrap();
    let token = "0x0381c1050d2c03e26ec59206af13486af3a58ec2"
        .parse()
        .unwrap();
    let weth = WETH.parse().unwrap();
    let weth_is_token0 = false;
    let scout = 20_000_000_000_000_000u128; // 0.02 WETH

    let fill = simulate_paper_buy(rpc, pool, token, weth, weth_is_token0, scout)
        .await
        .expect("sim should run");
    eprintln!(
        "MANHOOD paper buy: tokens={} weth={} price={} haircut_bps={} ok={}",
        fill.tokens, fill.weth, fill.price_weth_per_token, fill.haircut_bps, fill.ok
    );
    assert!(fill.ok, "clean fixture should be buyable+sellable");
    assert!(fill.tokens > 0.0, "buy must return a positive token amount");
    assert!(
        fill.price_weth_per_token > 0.0,
        "fill must have a real price"
    );
    assert_ne!(
        fill.haircut_bps,
        u64::MAX,
        "haircut must be finite for a clean token"
    );
    assert!(
        (fill.weth - 0.02).abs() < 1e-9,
        "weth spent equals the requested size"
    );
}
