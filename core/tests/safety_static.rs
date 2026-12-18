use radar_core::safety::bytecode::{classify_bytecode, BytecodeVerdict};
use radar_core::safety::{
    evaluate,
    liquidity::{LiquidityCheck, LiquidityConfig},
    GateInputs, GateOutcome,
};

#[test]
fn clean_oz_erc20_has_no_dangerous_selectors() {
    // Minimal runtime with only ERC20 selectors; no mint/pause/blacklist.
    // Selectors present: transfer(0xa9059cbb), balanceOf(0x70a08231)
    let code = hex::decode("63a9059cbb6370a08231").unwrap();
    let v = classify_bytecode(&code);
    assert!(matches!(v, BytecodeVerdict::Clean));
}

#[test]
fn detects_mint_selector() {
    // mint(address,uint256) selector 0x40c10f19 present
    let code = hex::decode("6340c10f19").unwrap();
    let v = classify_bytecode(&code);
    assert!(matches!(v, BytecodeVerdict::Dangerous(_)));
}

#[test]
fn selector_without_push4_prefix_is_not_flagged() {
    // Raw mint selector bytes (0x40c10f19) NOT preceded by PUSH4 (0x63):
    // an incidental 4-byte collision must NOT trigger a false positive.
    let incidental = hex::decode("aa40c10f19bb").unwrap();
    assert!(matches!(
        classify_bytecode(&incidental),
        BytecodeVerdict::Clean
    ));

    // Same selector, this time in a real dispatcher (PUSH4 prefix) -> flagged.
    let dispatched = hex::decode("6340c10f19").unwrap();
    assert!(matches!(
        classify_bytecode(&dispatched),
        BytecodeVerdict::Dangerous(_)
    ));
}

fn liq_ok() -> LiquidityCheck {
    LiquidityCheck {
        pool_weth_wei: 5_000_000_000_000_000_000,
        pool_token_supply_pct: 80,
        lp_holder_is_eoa_deployer: false,
    }
}
fn cfg() -> LiquidityConfig {
    LiquidityConfig {
        min_liq_wei: 2_000_000_000_000_000_000,
        min_pool_supply_pct: 60,
    }
}

#[test]
fn failed_simulation_rejects() {
    let i = GateInputs {
        token_address: "0xabc".into(),
        runtime_bytecode: vec![],
        liquidity: liq_ok(),
        sim_haircut_bps: None,
    };
    let outcome = evaluate(&i, &cfg(), 350);
    let GateOutcome::Reject(v) = outcome else {
        panic!("expected Reject, got {outcome:?}");
    };
    assert!(v.reject_reason.unwrap().contains("honeypot"));
}

#[test]
fn clean_token_passes() {
    let i = GateInputs {
        token_address: "0xabc".into(),
        runtime_bytecode: vec![],
        liquidity: liq_ok(),
        sim_haircut_bps: Some(198),
    };
    let outcome = evaluate(&i, &cfg(), 350);
    let GateOutcome::Pass(v) = outcome else {
        panic!("expected Pass, got {outcome:?}");
    };
    assert_eq!(v.haircut_bps, Some(198));
}

#[test]
fn high_haircut_rejects() {
    let i = GateInputs {
        token_address: "0xabc".into(),
        runtime_bytecode: vec![],
        liquidity: liq_ok(),
        sim_haircut_bps: Some(400),
    };
    let outcome = evaluate(&i, &cfg(), 350);
    let GateOutcome::Reject(v) = outcome else {
        panic!("expected Reject, got {outcome:?}");
    };
    assert!(v.reject_reason.unwrap().contains("haircut"));
}

#[test]
fn dangerous_bytecode_rejects() {
    // mint(address,uint256) selector 0x40c10f19 present in runtime. Dangerous
    // bytecode must reject even though `sim_haircut_bps: Some(100)` looks
    // clean — the bytecode screen is checked before liquidity/sim and always
    // wins regardless of liquidity state (see `safety::pre_sim_check`).
    let i = GateInputs {
        token_address: "0xabc".into(),
        runtime_bytecode: hex::decode("6340c10f19").unwrap(),
        liquidity: liq_ok(),
        sim_haircut_bps: Some(100),
    };
    let outcome = evaluate(&i, &cfg(), 350);
    let GateOutcome::Reject(v) = outcome else {
        panic!("expected Reject, got {outcome:?}");
    };
    assert!(v.reject_reason.unwrap().contains("dangerous function"));
}

#[test]
fn insufficient_liquidity_is_pending_not_rejected() {
    // Below `min_liq_wei` is not a terminal reject: this chain's pools launch
    // with ~0 WETH and accumulate it purely via organic buy-swaps, so "not
    // enough yet" just means "too early to judge" (see
    // `liquidity::LiquidityReject::InsufficientLiquidity` and
    // `crate::watcher`). The sim result here is irrelevant — `sim_haircut_bps`
    // is never even consulted because `pre_sim_check` short-circuits first.
    let low_liq = LiquidityCheck {
        pool_weth_wei: 1_000_000_000_000_000_000,
        pool_token_supply_pct: 80,
        lp_holder_is_eoa_deployer: false,
    };
    let i = GateInputs {
        token_address: "0xabc".into(),
        runtime_bytecode: vec![],
        liquidity: low_liq,
        sim_haircut_bps: Some(100),
    };
    let outcome = evaluate(&i, &cfg(), 350);
    match outcome {
        GateOutcome::Pending {
            pool_weth_wei,
            pool_supply_pct,
            ..
        } => {
            assert_eq!(pool_weth_wei, 1_000_000_000_000_000_000);
            assert_eq!(pool_supply_pct, Some(80));
        }
        other => panic!("expected Pending, got {other:?}"),
    }
}

#[test]
fn lp_held_by_deployer_rejects_even_with_high_liquidity() {
    // Distinct from `InsufficientLiquidity`: plenty of WETH is in the pool,
    // but the LP itself is unlocked in the deployer's hands — a permanent
    // structural red flag, not a timing artefact, so this must reject
    // immediately rather than go Pending.
    let bad_liq = LiquidityCheck {
        pool_weth_wei: 5_000_000_000_000_000_000,
        pool_token_supply_pct: 80,
        lp_holder_is_eoa_deployer: true,
    };
    let i = GateInputs {
        token_address: "0xabc".into(),
        runtime_bytecode: vec![],
        liquidity: bad_liq,
        sim_haircut_bps: Some(100),
    };
    let outcome = evaluate(&i, &cfg(), 350);
    let GateOutcome::Reject(v) = outcome else {
        panic!("expected Reject, got {outcome:?}");
    };
    assert!(v.reject_reason.unwrap().contains("deployer"));
}

#[test]
fn low_supply_in_pool_rejects_regardless_of_weth_liquidity() {
    // Plenty of WETH, but only a sliver of total token supply ever went into
    // the pool — any single holder could nuke it. Also a permanent
    // structural reject, not a Pending case.
    let bad_liq = LiquidityCheck {
        pool_weth_wei: 5_000_000_000_000_000_000,
        pool_token_supply_pct: 5,
        lp_holder_is_eoa_deployer: false,
    };
    let i = GateInputs {
        token_address: "0xabc".into(),
        runtime_bytecode: vec![],
        liquidity: bad_liq,
        sim_haircut_bps: Some(100),
    };
    let outcome = evaluate(&i, &cfg(), 350);
    let GateOutcome::Reject(v) = outcome else {
        panic!("expected Reject, got {outcome:?}");
    };
    assert!(v.reject_reason.unwrap().contains("supply in pool"));
}
