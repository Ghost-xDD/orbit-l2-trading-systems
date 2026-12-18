use alloy::primitives::{Address, Bytes, LogData};
use alloy::rpc::types::Log;
use radar_core::chain::swaps::{swap_from_log, SWAP_TOPIC0};

/// A real Robinhood Chain Uniswap V3 Swap log (captured 2026-07-12):
/// amount0 = +128_700_000_000_000, amount1 = -48_537_322_047_164_935_314_346,
/// liquidity = 36_819_258_015_569_838_458_222,
/// recipient = 0x44b3bc8f1b876218edaa02f80f7b427876444f6d.
fn real_swap_log() -> Log {
    let data = hex::decode(
        "0000000000000000000000000000000000000000000000000000750d4dc85800\
         fffffffffffffffffffffffffffffffffffffffffffff5b8c95807db6e57e456\
         0000000000000000000000000000000000004c3d2609c8d6c8dedd515945f9be\
         0000000000000000000000000000000000000000000007cbf9d9985f0629c56e\
         00000000000000000000000000000000000000000000000000000000000303d6",
    )
    .unwrap();
    let sender: Address = "0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc"
        .parse()
        .unwrap();
    let recipient: Address = "0x44b3bc8f1b876218edaa02f80f7b427876444f6d"
        .parse()
        .unwrap();
    Log {
        inner: alloy::primitives::Log {
            address: Address::ZERO,
            data: LogData::new_unchecked(
                vec![SWAP_TOPIC0, sender.into_word(), recipient.into_word()],
                Bytes::from(data),
            ),
        },
        ..Default::default()
    }
}

#[test]
fn decodes_real_swap_as_buy_when_weth_is_token0() {
    // WETH = token0 here: token0 (+) into pool, token1 (-) out => a buy.
    let ev = swap_from_log(&real_swap_log(), true).unwrap();
    assert!(ev.is_buy);
    assert_eq!(ev.trader, "0x44b3bc8f1b876218edaa02f80f7b427876444f6d");
    assert_eq!(ev.weth_amount, 128_700_000_000_000);
    assert_eq!(ev.token_amount, 48_537_322_047_164_935_314_346);
    assert_eq!(ev.active_liquidity, 36_819_258_015_569_838_458_222);
}

#[test]
fn same_log_is_a_sell_when_weth_is_token1() {
    // Flip the WETH ordering: now token0 (+, into pool) is the meme token => sell.
    let ev = swap_from_log(&real_swap_log(), false).unwrap();
    assert!(!ev.is_buy);
    // WETH is now token1 (the negative leg).
    assert_eq!(ev.weth_amount, 48_537_322_047_164_935_314_346);
    assert_eq!(ev.token_amount, 128_700_000_000_000);
}

#[test]
fn decodes_a_positive_finite_price_from_the_real_log() {
    // Exact-value price math is covered independently (see chain::mod's unit
    // tests against hand-crafted sqrtPriceX96 values); this just guards
    // against a decode regression (panic, 0, NaN, Inf) on a real log, in
    // either WETH orientation.
    let with_weth_token0 = swap_from_log(&real_swap_log(), true).unwrap();
    assert!(with_weth_token0.price_weth_per_token.is_finite());
    assert!(with_weth_token0.price_weth_per_token > 0.0);

    let with_weth_token1 = swap_from_log(&real_swap_log(), false).unwrap();
    assert!(with_weth_token1.price_weth_per_token.is_finite());
    assert!(with_weth_token1.price_weth_per_token > 0.0);

    // The two orientations must be reciprocals of the same raw ratio.
    let product = with_weth_token0.price_weth_per_token * with_weth_token1.price_weth_per_token;
    assert!((product - 1.0).abs() < 1e-6, "expected ~1.0, got {product}");
}

#[test]
fn rejects_wrong_topic_or_short_data() {
    // Wrong topic0.
    let bad_topic = Log {
        inner: alloy::primitives::Log {
            address: Address::ZERO,
            data: LogData::new_unchecked(
                vec![
                    alloy::primitives::B256::ZERO,
                    Address::ZERO.into_word(),
                    Address::ZERO.into_word(),
                ],
                Bytes::from(vec![0u8; 160]),
            ),
        },
        ..Default::default()
    };
    assert!(swap_from_log(&bad_topic, true).is_none());

    // Correct topic but truncated data.
    let short = Log {
        inner: alloy::primitives::Log {
            address: Address::ZERO,
            data: LogData::new_unchecked(
                vec![
                    SWAP_TOPIC0,
                    Address::ZERO.into_word(),
                    Address::ZERO.into_word(),
                ],
                Bytes::from(vec![0u8; 64]),
            ),
        },
        ..Default::default()
    };
    assert!(swap_from_log(&short, true).is_none());
}
