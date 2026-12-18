//! Phase 0 proofs for the 2026-07-26 Uniswap V4 copytrade plan
//! (`docs/superpowers/v4-execution/2026-07-26-uniswap-v4-copytrade.md`).
//!
//! Fixtures in `tests/fixtures/v4/` are RAW, UNMODIFIED `cast --json` output
//! captured live from Robinhood Chain (2026-07-26) for the plan's reference
//! trade (CARCAT, leader `0x65050a9b…40dc`, pool
//! `0x2c343fdc…cb03`):
//!   - `carcat_buy_receipt.json`  — tx `0x720e5334…cefe` (the plan's
//!     reference buy).
//!   - `carcat_sell_receipt.json` — tx `0x4961d57d…617d` (the same leader
//!     selling CARCAT back through the same pool).
//!   - `carcat_initialize_logs.json` — `PoolManager.Initialize` for that
//!     pool, block 19959448.
//!
//! These tests assert the Phase 0 checklist items that can be proven purely
//! from already-captured chain data (no live RPC needed to re-run them):
//! `Swap`/`Initialize` topic0s, the `PoolManager` address, and — the core
//! anti-hardcode invariant (plan §4.1) — that the `PoolKey` decoded from the
//! `Initialize` log reproduces the `PoolId` observed in both the buy and
//! sell `Swap` logs, byte-for-byte.

use alloy::primitives::{Address, B256};
use alloy::rpc::types::{Log, TransactionReceipt};
use radar_core::venues::extract::is_recognized_swap_log;
use radar_core::venues::PoolKey;

const POOL_MANAGER: &str = "0x8366a39cc670b4001a1121b8f6a443a643e40951";
const REFERENCE_POOL_ID: &str =
    "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03";
const V4_SWAP_TOPIC0: &str = "0x40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f";
const V4_INITIALIZE_TOPIC0: &str =
    "0xdd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438";

fn load_receipt(name: &str) -> TransactionReceipt {
    let path = format!("{}/tests/fixtures/v4/{name}", env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parsing {path}: {e}"))
}

fn load_logs(name: &str) -> Vec<Log> {
    let path = format!("{}/tests/fixtures/v4/{name}", env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parsing {path}: {e}"))
}

fn v4_swap_pool_id(receipt: &TransactionReceipt) -> B256 {
    let topic0: B256 = V4_SWAP_TOPIC0.parse().unwrap();
    receipt
        .inner
        .logs()
        .iter()
        .find(|l| l.topics().first() == Some(&topic0))
        .and_then(|l| l.topics().get(1).copied())
        .expect("fixture should contain a PoolManager.Swap log with a PoolId topic")
}

#[test]
fn buy_receipt_has_a_recognized_v4_swap_log_from_the_pool_manager() {
    let receipt = load_receipt("carcat_buy_receipt.json");
    let pool_manager: Address = POOL_MANAGER.parse().unwrap();
    let swap_log = receipt
        .inner
        .logs()
        .iter()
        .find(|l| is_recognized_swap_log(l))
        .expect("buy receipt should contain a recognized swap log");
    assert_eq!(swap_log.inner.address, pool_manager);
    assert_eq!(
        v4_swap_pool_id(&receipt),
        REFERENCE_POOL_ID.parse::<B256>().unwrap()
    );
}

#[test]
fn sell_receipt_has_a_recognized_v4_swap_log_on_the_same_pool() {
    let receipt = load_receipt("carcat_sell_receipt.json");
    let pool_manager: Address = POOL_MANAGER.parse().unwrap();
    let swap_log = receipt
        .inner
        .logs()
        .iter()
        .find(|l| is_recognized_swap_log(l))
        .expect("sell receipt should contain a recognized swap log");
    assert_eq!(swap_log.inner.address, pool_manager);
    // Same PoolId as the buy — proves both legs traded the exact same pool,
    // keyed off PoolId at runtime rather than any hardcoded pool address
    // (plan's scope note).
    assert_eq!(
        v4_swap_pool_id(&receipt),
        REFERENCE_POOL_ID.parse::<B256>().unwrap()
    );
}

#[test]
fn initialize_log_is_emitted_by_the_pool_manager_with_the_expected_topic0() {
    let logs = load_logs("carcat_initialize_logs.json");
    let topic0: B256 = V4_INITIALIZE_TOPIC0.parse().unwrap();
    let pool_manager: Address = POOL_MANAGER.parse().unwrap();
    let init_log = logs
        .iter()
        .find(|l| l.topics().first() == Some(&topic0))
        .expect("fixture should contain an Initialize log");
    assert_eq!(init_log.inner.address, pool_manager);
    assert_eq!(
        init_log.topics().get(1).copied(),
        Some(REFERENCE_POOL_ID.parse::<B256>().unwrap())
    );
}

/// The core anti-hardcode check (plan §4.1): decode the full `PoolKey` from
/// the live `Initialize` log and prove `keccak256(abi.encode(PoolKey)) ==
/// PoolId` — the invariant that lets any future `PoolKey` source (registry,
/// indexer, even untrusted router calldata) be trusted only if it
/// reproduces a `PoolId` we actually observed on-chain.
#[test]
fn poolkey_decoded_from_the_initialize_log_reproduces_the_observed_pool_id() {
    let logs = load_logs("carcat_initialize_logs.json");
    let topic0: B256 = V4_INITIALIZE_TOPIC0.parse().unwrap();
    let init_log = logs
        .iter()
        .find(|l| l.topics().first() == Some(&topic0))
        .expect("fixture should contain an Initialize log");

    let topics = init_log.topics();
    let pool_id = topics[1];
    let currency0 = Address::from_word(topics[2]);
    let currency1 = Address::from_word(topics[3]);

    // data: fee (uint24), tickSpacing (int24), hooks (address), sqrtPriceX96
    // (uint160), tick (int24) — one 32-byte word each (§2.2).
    let data = init_log.data().data.as_ref();
    assert_eq!(
        data.len(),
        32 * 5,
        "Initialize data should be exactly 5 ABI words"
    );
    // fee is uint24: last 4 bytes of the first 32-byte word (top byte 0).
    let fee = u32::from_be_bytes(data[28..32].try_into().unwrap());
    let tick_spacing = i32::from_be_bytes(data[60..64].try_into().unwrap());
    let hooks = Address::from_slice(&data[76..96]);

    let key = PoolKey {
        currency0: format!("{currency0:#x}"),
        currency1: format!("{currency1:#x}"),
        fee,
        tick_spacing,
        hooks: format!("{hooks:#x}"),
    };

    // Pin the decoded fields against the plan's documented reference values
    // (§2.2) so a fixture/decode regression is caught, not just a hash
    // coincidence.
    assert_eq!(key.currency0, "0x0000000000000000000000000000000000000000");
    assert_eq!(key.currency1, "0xf12d7850fdfacb3aef433b96a76774a62353cccc");
    assert_eq!(key.fee, 0);
    assert_eq!(key.tick_spacing, 200);
    assert_eq!(key.hooks, "0x31200554eca1eff6d130dbec7975afa1234b60cc");

    assert!(
        key.verify(pool_id),
        "keccak256(abi.encode(PoolKey)) must reproduce the observed PoolId"
    );
    assert_eq!(pool_id, REFERENCE_POOL_ID.parse::<B256>().unwrap());
}
