use echo_fire::fire::sell_block;
use echo_fire::preset::Preset;
use echo_fire::score::score_pool;
use echo_fire::swap::{Side, Swap};

#[test]
fn every_row_sells_at_buy_plus_5_and_a_lone_miss_does_not_rank() {
    let raw = include_str!("../fixtures/w44-replay.json");
    let rows: Vec<serde_json::Value> = serde_json::from_str(raw).unwrap();
    assert_eq!(rows.iter().filter(|r| r["hit"] == false).count(), 8);
    for row in &rows {
        let buy = row["buy_block"].as_u64().unwrap();
        assert_eq!(sell_block(buy), buy + 5);
        if row["hit"] == false {
            let swap = Swap {
                pool: row["symbol"].as_str().unwrap().into(),
                symbol: row["symbol"].as_str().unwrap().into(),
                block: buy,
                trader: "self".into(),
                side: Side::Buy,
                quote_usd: 600.0,
                price: 1.0,
                liquidity_usd: 18_000.0,
                hook_is_pons: true,
                sized: true,
            };
            assert!(score_pool(&[swap], Preset::Usd600, buy + 30).is_none());
        }
    }
}
