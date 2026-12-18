//! Wallet-free V2 live executor structural predicates (mirrors `v4_live_executor.rs`).
//!
//! Covers calldata selector shape, Transfer-log fill credits, and recon
//! classification for V2 custody. Funded enter-live E2E remains a deployment gate.

use alloy::primitives::{Address, B256, U256};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol_types::SolCall;
use radar_core::execution::executor::erc20_credited;
use radar_core::execution::wallet::RadarSwapperV2;
use radar_core::execution::{classify_recon, ReconVerdict};

const WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
/// `bytes4(keccak256("buy(address,address,bool,uint256,uint256,uint256)"))`
const BUY_SELECTOR: [u8; 4] = [0x94, 0x7e, 0xa8, 0xe0];
/// `bytes4(keccak256("sell(address,address,bool,uint256,uint256,uint256)"))`
const SELL_SELECTOR: [u8; 4] = [0xb2, 0x88, 0xef, 0xf1];
const RECON_TOL: f64 = 0.05;

fn addr(byte: u8) -> Address {
    Address::new([byte; 20])
}

fn weth() -> Address {
    WETH.parse().unwrap()
}

fn receipt_with_transfer(token: Address, recipient: Address, value: u128) -> TransactionReceipt {
    let topic0: B256 = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
        .parse()
        .unwrap();
    let from = addr(0xf0);
    let data = format!("0x{value:064x}");
    let raw = serde_json::json!({
        "status": "0x1",
        "cumulativeGasUsed": "0x1",
        "logs": [{
            "address": format!("{token:#x}"),
            "topics": [
                format!("{topic0:#x}"),
                format!("{:#x}", B256::from(from.into_word())),
                format!("{:#x}", B256::from(recipient.into_word())),
            ],
            "data": data,
            "blockHash": format!("{:#x}", B256::ZERO),
            "blockNumber": "0x1",
            "transactionHash": format!("{:#x}", B256::repeat_byte(0xab)),
            "transactionIndex": "0x0",
            "logIndex": "0x0",
            "removed": false
        }],
        "logsBloom": format!("0x{}", "00".repeat(256)),
        "type": "0x2",
        "transactionHash": format!("{:#x}", B256::repeat_byte(0xab)),
        "transactionIndex": "0x0",
        "blockHash": format!("{:#x}", B256::ZERO),
        "blockNumber": "0x1",
        "gasUsed": "0x5208",
        "effectiveGasPrice": "0x1",
        "from": format!("{from:#x}"),
        "to": format!("{recipient:#x}"),
        "contractAddress": null
    });
    serde_json::from_value(raw).expect("synthetic Transfer receipt must deserialize")
}

#[test]
fn v2_buy_calldata_starts_with_buy_selector() {
    let pool = addr(0x11);
    let token = addr(0x22);
    let call = RadarSwapperV2::buyCall {
        pool,
        token,
        wethIsToken0: true,
        wethIn: U256::from(1u64),
        minTokensOut: U256::from(1u64),
        feeBps: U256::from(30u64),
    };
    let data = call.abi_encode();
    assert!(
        data.starts_with(&BUY_SELECTOR),
        "buy selector mismatch: {:02x?}",
        &data[..4]
    );
}

#[test]
fn v2_sell_calldata_starts_with_sell_selector() {
    let pool = addr(0x11);
    let token = addr(0x22);
    let call = RadarSwapperV2::sellCall {
        pool,
        token,
        wethIsToken0: false,
        tokenIn: U256::from(1u64),
        minWethOut: U256::from(1u64),
        feeBps: U256::from(30u64),
    };
    let data = call.abi_encode();
    assert!(
        data.starts_with(&SELL_SELECTOR),
        "sell selector mismatch: {:02x?}",
        &data[..4]
    );
}

#[test]
fn v2_erc20_credited_reads_transfer_to_swapper() {
    let token = addr(0xaa);
    let swapper = addr(0xbb);
    let receipt = receipt_with_transfer(token, swapper, 1_000_000_000_000_000_000);
    let credited = erc20_credited(&receipt, token, swapper);
    assert_eq!(credited, 1_000_000_000_000_000_000);
}

#[test]
fn v2_recon_accepts_near_match_within_tolerance() {
    // 3% short of recorded size — fee-on-transfer noise, not MissingBalance.
    let verdict = classify_recon(100.0, 97.0, RECON_TOL);
    assert_ne!(verdict, ReconVerdict::MissingBalance);
}

#[test]
fn v2_recon_flags_near_zero_as_missing() {
    let verdict = classify_recon(100.0, 0.1, RECON_TOL);
    assert_eq!(verdict, ReconVerdict::MissingBalance);
}

#[test]
fn weth_address_parses() {
    assert_eq!(weth(), WETH.parse::<Address>().unwrap());
}
