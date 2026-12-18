use radar_core::chain::swaps::SwapEvent;
use radar_core::metrics::MetricsAccumulator;

fn swap(trader: &str, is_buy: bool, token_amount: u128, active_liquidity: u128) -> SwapEvent {
    SwapEvent {
        trader: trader.to_string(),
        is_buy,
        weth_amount: 1_000_000_000_000_000,
        token_amount,
        active_liquidity,
        price_weth_per_token: 0.0,
        tx_hash: None,
    }
}

#[test]
fn record_swap_counts_buys_sells_and_unique_buyers() {
    let mut acc = MetricsAccumulator::new(1000);
    acc.record_swap(&swap("0xAAA", true, 100, 500), 1010);
    acc.record_swap(&swap("0xAAA", true, 50, 600), 1020); // same buyer again
    acc.record_swap(&swap("0xBBB", true, 30, 700), 1030);
    acc.record_swap(&swap("0xCCC", false, 40, 650), 1040); // a sell
    let m = acc.snapshot(1060, Some(50));
    assert_eq!(m.unique_buyers, 2);
    assert_eq!(m.buy_count, 3);
    assert_eq!(m.sell_count, 1);
    assert!(!m.funding_resolved); // swaps never resolve funding
    assert!(m.liquidity_growing); // 500 -> 650 across the window
}

#[test]
fn top10_pct_reflects_demand_concentration() {
    let mut acc = MetricsAccumulator::new(0);
    // One whale buys 900, ten minnows buy 10 each -> whale dominates top10.
    acc.record_swap(&swap("0xwhale", true, 900, 100), 1);
    for i in 0..10 {
        acc.record_swap(&swap(&format!("0xminnow{i}"), true, 10, 100), 2);
    }
    let m = acc.snapshot(60, None);
    // total bought = 1000; top10 buyers = whale(900) + 9 minnows(90) = 990.
    assert!((m.top10_pct - 99.0).abs() < 0.01, "got {}", m.top10_pct);
}

#[test]
fn top10_pct_defaults_to_100_with_no_buys() {
    let acc = MetricsAccumulator::new(0);
    let m = acc.snapshot(60, None);
    assert_eq!(m.top10_pct, 100.0);
}

#[test]
fn counts_unique_buyers_and_sources() {
    let mut acc = MetricsAccumulator::new(1000 /* launch ts */);
    acc.record_buy("0xbuyer1", Some("0xsrcA"), 1010);
    acc.record_buy("0xbuyer1", Some("0xsrcA"), 1020); // dup buyer
    acc.record_buy("0xbuyer2", Some("0xsrcB"), 1030);
    acc.record_buy("0xbuyer3", Some("0xsrcA"), 1040); // shared source
    acc.record_sell("0xbuyer2", 1050);
    let m = acc.snapshot(1060, None);
    assert_eq!(m.unique_buyers, 3);
    assert_eq!(m.distinct_funding_sources, 2); // srcA, srcB
    assert_eq!(m.buy_count, 4);
    assert_eq!(m.sell_count, 1);
    assert_eq!(m.age_secs, 60);
}

#[test]
fn record_funding_populates_diversity_and_flips_resolved() {
    let mut acc = MetricsAccumulator::new(1000);
    // Three buyers seen on the feed (funding not resolved yet).
    acc.record_swap(&swap("0xbuyer1", true, 100, 500), 1010);
    acc.record_swap(&swap("0xbuyer2", true, 100, 500), 1020);
    acc.record_swap(&swap("0xbuyer3", true, 100, 500), 1030);
    let pre = acc.snapshot(1060, None);
    assert!(!pre.funding_resolved);
    assert_eq!(pre.distinct_funding_sources, 0);

    // Resolver answers asynchronously: two share a funder (a bundle tell).
    acc.record_funding("0xbuyer1", "0xFUNDER_A");
    acc.record_funding("0xbuyer2", "0xfunder_a"); // same funder, different case
    acc.record_funding("0xbuyer3", "0xFUNDER_B");
    let post = acc.snapshot(1060, None);
    assert!(post.funding_resolved);
    assert_eq!(
        post.distinct_funding_sources, 2,
        "funder_a + funder_b, case-folded"
    );
    assert_eq!(post.unique_buyers, 3);
}

#[test]
fn addresses_are_case_normalized() {
    let mut acc = MetricsAccumulator::new(0);
    acc.record_buy("0xAbC123", Some("0xSourceOne"), 10);
    acc.record_buy("0xabc123", Some("0xsourceone"), 20); // same buyer+source, different case
    let m = acc.snapshot(30, None);
    assert_eq!(m.unique_buyers, 1);
    assert_eq!(m.distinct_funding_sources, 1);
    assert_eq!(m.buy_count, 2);
}
