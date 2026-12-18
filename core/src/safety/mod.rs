pub mod bytecode;
pub mod liquidity;
pub mod simulate;

use crate::types::Verdict;

pub struct GateInputs {
    pub token_address: String,
    pub runtime_bytecode: Vec<u8>,
    pub liquidity: liquidity::LiquidityCheck,
    pub sim_haircut_bps: Option<u64>, // from Task 6; None => sim failed
}

/// The gate's decision for one launch. Unlike a plain pass/reject `Verdict`,
/// `Pending` is not terminal: it means the launch is too early to judge (the
/// pool hasn't accumulated enough WETH yet), not that anything is wrong with
/// it. The caller is expected to watch for liquidity to arrive and re-run the
/// gate — see `crate::watcher` and `pipeline::run`.
#[derive(Debug, Clone)]
pub enum GateOutcome {
    Pass(Verdict),
    Reject(Verdict),
    Pending {
        token_address: String,
        pool_weth_wei: u128,
        pool_supply_pct: Option<u8>,
    },
}

/// Bytecode + liquidity/structure checks only — no simulation required.
/// Returns `Some(outcome)` when the gate can already be decided (a hard
/// reject, or `Pending` because liquidity hasn't accumulated yet), letting
/// the caller skip running the honeypot simulation entirely. Simulating a
/// buy against near-empty reserves is both wasteful and misleading — a tiny
/// pool can make an otherwise-clean buy revert or show absurd slippage,
/// mislabeling a merely-early token as a honeypot.
///
/// Returns `None` when liquidity/structure are already fine and the
/// simulation is the only remaining question — call [`finalize_with_sim`]
/// next.
pub fn pre_sim_check(
    token_address: &str,
    runtime_bytecode: &[u8],
    liquidity: &liquidity::LiquidityCheck,
    liq_cfg: &liquidity::LiquidityConfig,
) -> Option<GateOutcome> {
    let pct = Some(liquidity.pool_token_supply_pct);

    if let bytecode::BytecodeVerdict::Dangerous(f) = bytecode::classify_bytecode(runtime_bytecode) {
        return Some(GateOutcome::Reject(reject(
            token_address,
            &format!("dangerous function: {f}"),
            pct,
        )));
    }

    match liquidity::check_liquidity(liquidity, liq_cfg) {
        Err(liquidity::LiquidityReject::InsufficientLiquidity(w)) => Some(GateOutcome::Pending {
            token_address: token_address.to_string(),
            pool_weth_wei: w,
            pool_supply_pct: pct,
        }),
        Err(other) => Some(GateOutcome::Reject(reject(
            token_address,
            &other.reason(),
            pct,
        ))),
        Ok(()) => None,
    }
}

/// Sim-authoritative decision, called once liquidity/structure are already
/// known-good (either `pre_sim_check` returned `None`, or — in the pending
/// path — a re-gate found liquidity has crossed the floor).
pub fn finalize_with_sim(
    token_address: &str,
    sim_haircut_bps: Option<u64>,
    max_haircut_bps: u64,
    pool_supply_pct: Option<u8>,
) -> GateOutcome {
    match sim_haircut_bps {
        None => GateOutcome::Reject(reject(
            token_address,
            "honeypot: simulation failed",
            pool_supply_pct,
        )),
        Some(h) if h > max_haircut_bps => GateOutcome::Reject(reject(
            token_address,
            &format!("haircut {h}bps exceeds max"),
            pool_supply_pct,
        )),
        Some(h) => GateOutcome::Pass(Verdict {
            token_address: token_address.to_string(),
            passed: true,
            reject_reason: None,
            haircut_bps: Some(h),
            pool_supply_pct,
        }),
    }
}

/// Convenience wrapper composing `pre_sim_check` + `finalize_with_sim` for
/// callers that already have a `sim_haircut_bps` in hand (e.g. unit tests, or
/// `run_gate` after it decided the sim was worth running).
pub fn evaluate(
    inputs: &GateInputs,
    liq_cfg: &liquidity::LiquidityConfig,
    max_haircut_bps: u64,
) -> GateOutcome {
    if let Some(outcome) = pre_sim_check(
        &inputs.token_address,
        &inputs.runtime_bytecode,
        &inputs.liquidity,
        liq_cfg,
    ) {
        return outcome;
    }
    finalize_with_sim(
        &inputs.token_address,
        inputs.sim_haircut_bps,
        max_haircut_bps,
        Some(inputs.liquidity.pool_token_supply_pct),
    )
}

fn reject(token: &str, reason: &str, pool_supply_pct: Option<u8>) -> Verdict {
    Verdict {
        token_address: token.to_string(),
        passed: false,
        reject_reason: Some(reason.to_string()),
        haircut_bps: None,
        pool_supply_pct,
    }
}

/// Public constructor for a reject verdict, used by the pipeline when the gate
/// itself errors (e.g. RPC failure) before liquidity was ever fetched — so
/// `pool_supply_pct` is genuinely unknown here, not just omitted — and when
/// finalizing a `Pending` launch that never crossed the liquidity floor.
pub fn reject_verdict(token: &str, reason: &str) -> Verdict {
    reject(token, reason, None)
}
