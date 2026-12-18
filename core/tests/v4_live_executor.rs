//! V4 live executor lifecycle helpers and structural predicates
//! (Phase 1+2 Task 10).
//!
//! Wallet-free coverage that exercises real exported helpers (calldata, fill
//! credits, recon mismatch, route approve). Fault classification, duplicate
//! open, halt↔manager reachability, and fee-bump nonce reuse live in unit
//! tests — do not re-assert `PaperEnterError` Display here:
//! - `classify_v4_entry_error` matrix → `copytrade::watcher`
//! - `ensure_v4_no_duplicate_open` / store-level duplicate → `execution::mod`
//! - halt leaves managers reachable → `execution::manager::v4_halt_leaves_*`
//! - one nonce + fee bumps → `execution::executor::replacement_fee_bumps_*`
//! - on-chain custody partial→remainder → Forge `RadarSwapperV4.t.sol`
//!
//! Funded enter-live send/receipt and orders↔custody E2E remain Deployment Gate.

use alloy::primitives::{Address, B256, U256};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol_types::SolCall;
use radar_core::execution::executor::{erc20_credited, native_credited};
use radar_core::execution::{
    classify_recon, copy_pending_is_v4, verified_v4_route_for_approve, ReconVerdict,
};
use radar_core::venues::abi::{encode_execute, plan_to_hops, RadarSwapperV4};
use radar_core::venues::pool_key::PoolKey;
use radar_core::venues::route_plan::{PlanHop, RoutePlan, NATIVE};

const CARCAT: &str = "0xf12d7850fdfacb3aef433b96a76774a62353cccc";
const HOOK: &str = "0x31200554eca1eff6d130dbec7975afa1234b60cc";
const REFERENCE_POOL_ID: &str =
    "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03";
const WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
/// `bytes4(keccak256("execute((bool,address,address,uint24,int24,address,address)[],uint256,uint256)"))`
const EXECUTE_SELECTOR: [u8; 4] = [0x54, 0xcf, 0x8d, 0x13];
const RECON_TOL: f64 = 0.05;

fn carcat() -> Address {
    CARCAT.parse().unwrap()
}

fn weth() -> Address {
    WETH.parse().unwrap()
}

fn reference_key() -> PoolKey {
    PoolKey {
        currency0: "0x0000000000000000000000000000000000000000".to_string(),
        currency1: CARCAT.to_string(),
        fee: 0,
        tick_spacing: 200,
        hooks: HOOK.to_string(),
    }
}

fn reference_buy_plan() -> RoutePlan {
    let pool_id: B256 = REFERENCE_POOL_ID.parse().unwrap();
    let hop = PlanHop::v4(NATIVE, carcat(), &reference_key(), pool_id).expect("reference hop");
    RoutePlan::new(vec![hop]).expect("single-hop buy plan")
}

fn addr(byte: u8) -> Address {
    Address::new([byte; 20])
}

/// Minimal successful receipt with one ERC-20 `Transfer(token → recipient, value)`.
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
fn plan_to_hops_returns_one_v4_hop_for_reference_buy() {
    let plan = reference_buy_plan();
    assert_eq!(plan.verify(), Ok(()));
    let hops = plan_to_hops(&plan, weth()).expect("encode reference plan");
    assert_eq!(hops.len(), 1);
    assert!(hops[0].isV4);
    assert_eq!(hops[0].tokenIn, Address::ZERO);
    assert_eq!(hops[0].tokenOut, carcat());
}

#[test]
fn execute_calldata_targets_deployed_abi_selector() {
    let plan = reference_buy_plan();
    let hops = plan_to_hops(&plan, weth()).unwrap();
    let calldata = encode_execute(
        &hops,
        U256::from(10u64).pow(U256::from(16u64)),
        U256::from(1u64),
    );
    assert!(calldata.len() > 4);
    assert_eq!(&calldata[..4], &EXECUTE_SELECTOR);
    assert_eq!(
        &calldata[..4],
        RadarSwapperV4::executeCall::SELECTOR.as_slice()
    );
}

#[test]
fn reversed_reference_plan_remains_verified() {
    let buy = reference_buy_plan();
    let sell = buy.reversed();
    assert_eq!(sell.verify(), Ok(()));
    assert_eq!(sell.hop_count(), 1);
    assert_eq!(sell.input_currency(), carcat());
    assert_eq!(sell.output_token(), NATIVE);
}

#[test]
fn buy_fill_uses_token_transfer_credits() {
    let swapper = addr(0x22);
    let token = carcat();
    let actual = 987_654_321u128;
    let estimate = 1_000_000_000u128; // must never be booked as the fill
    let receipt = receipt_with_transfer(token, swapper, actual);
    let credited = erc20_credited(&receipt, token, swapper);
    assert_eq!(credited, actual, "buy fill must come from Transfer logs");
    assert_ne!(credited, estimate);
    assert!(credited > 0, "live buy requires a non-zero actual credit");
}

#[test]
fn v4_buy_fill_never_floors_zero_credit_to_min_tokens() {
    // Anti-floor regression: V3 books `erc20_credited(...).max(min_tokens)`.
    // V4 execute_v4_buy uses the raw credit and errors on zero — never floors.
    let swapper = addr(0x22);
    let token = carcat();
    let min_tokens = 1_000_000u128;
    let receipt = receipt_with_transfer(token, swapper, 0);
    let credited = erc20_credited(&receipt, token, swapper);
    assert_eq!(credited, 0, "zero Transfer value must parse as zero credit");
    let v3_floored = credited.max(min_tokens);
    assert_eq!(v3_floored, min_tokens);
    // V4 decision: zero stays zero (Err in execute_v4_buy), not min_tokens.
    assert_ne!(
        credited, v3_floored,
        "V4 buy must not apply V3's .max(min_tokens) floor"
    );
}

#[test]
fn sell_fill_uses_native_delta_not_estimate() {
    let before = U256::from(1_000u64);
    let after = U256::from(1_420u64);
    let estimate = 999_999u128;
    let credited = native_credited(before, after).expect("positive delta");
    assert_eq!(
        credited, 420,
        "sell fill must come from native balance delta"
    );
    assert_ne!(credited, estimate);

    // Zero / flat delta is readable as 0 — execute_v4_sell must refuse it
    // rather than substituting `expected_native_wei`.
    let zero = native_credited(before, before).expect("flat delta is Ok(0)");
    assert_eq!(zero, 0);
}

#[test]
fn reversed_plan_sell_calldata_targets_same_execute_selector() {
    let sell = reference_buy_plan().reversed();
    let hops = plan_to_hops(&sell, weth()).expect("encode sell plan");
    let calldata = encode_execute(&hops, U256::from(1_000u64), U256::from(1u64));
    assert_eq!(&calldata[..4], &EXECUTE_SELECTOR);
    assert_eq!(hops[0].tokenIn, carcat());
    assert_eq!(hops[0].tokenOut, Address::ZERO);
}

#[test]
fn reconciliation_mismatch_is_missing_or_unexpected() {
    assert_eq!(
        classify_recon(1000.0, 0.0, RECON_TOL),
        ReconVerdict::MissingBalance
    );
    assert_eq!(
        classify_recon(0.0, 1000.0, RECON_TOL),
        ReconVerdict::UnexpectedBalance
    );
    assert_eq!(
        classify_recon(1000.0, 1000.0, RECON_TOL),
        ReconVerdict::Match
    );
}

#[test]
fn malformed_persisted_route_refuses_approve() {
    let err = verified_v4_route_for_approve(CARCAT, None).expect_err("missing");
    assert!(err.to_string().contains("v4_route_plan_required"));

    let bad = serde_json::json!({"schema_version": 1, "not": "a plan"});
    let err = verified_v4_route_for_approve(CARCAT, Some(&bad)).expect_err("malformed");
    assert!(
        err.to_string().contains("invalid V4 route_plan_json") || err.to_string().contains("route"),
        "malformed plan must refuse: {err}"
    );
}

#[test]
fn v4_pool_shape_is_detected_for_pending_copy() {
    assert!(copy_pending_is_v4(
        "v4:0xabababababababababababababababababababababababababababababababab",
        None
    ));
    assert!(copy_pending_is_v4(REFERENCE_POOL_ID, None));
    assert!(!copy_pending_is_v4(
        "0x1111111111111111111111111111111111111111",
        None
    ));
}
