//! Route plan reconstruction against real, unmodified chain data.
//!
//! The fixtures in `tests/fixtures/v4/` are raw `cast --json` output captured
//! live from Robinhood Chain on 2026-07-26 for the reference CARCAT trade
//! (leader `0x65050a9b…40dc`, pool `0x2c343fdc…cb03`). Unit tests can only
//! prove the algorithm is self-consistent; these prove it agrees with a
//! transaction that actually happened.
//!
//! Two properties of that receipt make it the right fixture, and both would
//! break a naive implementation:
//!
//! 1. The output token settles to `0x3391a3…c07d`, NOT to the leader
//!    address. Any reconstruction driven by "the transfer that reached the
//!    leader" finds nothing here.
//! 2. The leader spends 0.594 ETH but only 0.58806 reaches the pool — the
//!    hook skims 1%. Any reconstruction that chains hops by matching amounts
//!    rejects this route.

use alloy::primitives::{Address, B256};
use alloy::rpc::types::TransactionReceipt;
use radar_core::venues::route_plan::{HopVenue, PlanRejection, NATIVE};
use radar_core::venues::swap_legs::PoolContext;
use radar_core::venues::{exit_plan_from_context, plan_from_context, PoolKey};

const POOL_MANAGER: &str = "0x8366a39cc670b4001a1121b8f6a443a643e40951";
const REFERENCE_POOL_ID: &str =
    "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03";
const CARCAT: &str = "0xf12d7850fdfacb3aef433b96a76774a62353cccc";
const HOOK: &str = "0x31200554eca1eff6d130dbec7975afa1234b60cc";

fn load_receipt(name: &str) -> TransactionReceipt {
    let path = format!("{}/tests/fixtures/v4/{name}", env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parsing {path}: {e}"))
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

fn warm_context() -> PoolContext {
    let mut ctx = PoolContext::default();
    ctx.v4_keys
        .insert(REFERENCE_POOL_ID.parse::<B256>().unwrap(), reference_key());
    ctx
}

fn pool_manager() -> Address {
    POOL_MANAGER.parse().unwrap()
}

fn carcat() -> Address {
    CARCAT.parse().unwrap()
}

#[test]
fn reconstructs_the_reference_buy_as_a_single_native_hop() {
    let receipt = load_receipt("carcat_buy_receipt.json");
    let plan = plan_from_context(&receipt, &warm_context(), pool_manager(), carcat())
        .expect("the reference buy should reconstruct");

    assert_eq!(plan.hop_count(), 1);
    assert_eq!(
        plan.input_currency(),
        NATIVE,
        "the leader entered from native ETH"
    );
    assert_eq!(plan.output_token(), carcat());

    let hop = &plan.hops()[0];
    assert_eq!(hop.venue, HopVenue::V4);
    assert_eq!(hop.fee, Some(0));
    assert_eq!(hop.tick_spacing, Some(200));
    assert_eq!(hop.hooks, Some(HOOK.parse::<Address>().unwrap()));
    assert_eq!(
        hop.pool_id,
        Some(REFERENCE_POOL_ID.parse::<B256>().unwrap())
    );
}

/// The whole safety argument in one assertion: the key the contract would
/// rebuild from this plan's own fields hashes to the `PoolId` the chain
/// actually emitted.
#[test]
fn the_reconstructed_buy_passes_the_anti_hardcode_check() {
    let receipt = load_receipt("carcat_buy_receipt.json");
    let plan = plan_from_context(&receipt, &warm_context(), pool_manager(), carcat()).unwrap();
    assert_eq!(plan.verify(), Ok(()));
    assert_eq!(
        plan.hops()[0].implied_pool_key().unwrap(),
        reference_key(),
        "the implied key must equal the one the Initialize log produced"
    );
}

/// The sell leg starts from the token we hold, so it uses the exit planner.
/// The fixture's `Swap` reads `amount0 = +101694023484130704` (native ETH out
/// to the caller) and `amount1 = -325688774269559239959322` (CARCAT owed by
/// the caller, i.e. the input) — the same caller-perspective convention as
/// the buy, with the signs flipped.
#[test]
fn reconstructs_the_reference_sell_as_the_reverse_of_the_buy() {
    let sell = load_receipt("carcat_sell_receipt.json");
    let plan = exit_plan_from_context(&sell, &warm_context(), pool_manager(), carcat(), NATIVE)
        .expect("the reference sell should reconstruct");
    assert_eq!(plan.input_currency(), carcat());
    assert_eq!(plan.output_token(), NATIVE);
    assert_eq!(plan.verify(), Ok(()));

    let buy = load_receipt("carcat_buy_receipt.json");
    let buy_plan = plan_from_context(&buy, &warm_context(), pool_manager(), carcat()).unwrap();
    assert_eq!(
        plan.plan_hash(),
        buy_plan.reversed().plan_hash(),
        "the observed sell must be exactly the plan we would have built by reversing the buy"
    );
}

/// A cold registry is the common transient case and must stay
/// distinguishable from a genuinely unsupported route.
#[test]
fn a_cold_pool_key_reports_unknown_currencies_not_a_missing_route() {
    let receipt = load_receipt("carcat_buy_receipt.json");
    let err = plan_from_context(&receipt, &PoolContext::default(), pool_manager(), carcat())
        .expect_err("no key means no plan");
    assert_eq!(err, PlanRejection::UnknownCurrencies);
    assert_eq!(err.as_str(), "plan_unknown_currencies");
}

/// A `PoolManager.Swap` topic0 seen at some other contract is a collision,
/// not a V4 swap, and must never become a hop.
#[test]
fn a_swap_from_an_unexpected_pool_manager_is_rejected() {
    let receipt = load_receipt("carcat_buy_receipt.json");
    let wrong: Address = "0x000000000000000000000000000000000000dead"
        .parse()
        .unwrap();
    assert_eq!(
        plan_from_context(&receipt, &warm_context(), wrong, carcat()).unwrap_err(),
        PlanRejection::WrongPoolManager
    );
}
