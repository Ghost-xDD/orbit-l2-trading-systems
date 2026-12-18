pub struct LiquidityCheck {
    pub pool_weth_wei: u128,
    pub pool_token_supply_pct: u8,
    pub lp_holder_is_eoa_deployer: bool,
}

pub struct LiquidityConfig {
    pub min_liq_wei: u128,
    pub min_pool_supply_pct: u8,
}

/// Why a launch failed the liquidity/structure check. Distinguishes the one
/// condition that's a timing artefact — `InsufficientLiquidity` — from the
/// ones that are permanently disqualifying no matter how much later trading
/// happens. On this chain pools launch with ~0 WETH and accumulate it purely
/// through organic buy-swaps (verified live: the initial LP mint is entirely
/// one-sided, all token / zero WETH — see `docs/STATUS.md`), so "not enough
/// liquidity yet" at gate time is not evidence of anything wrong; the caller
/// (`pipeline::run`) watches the live swap feed for it to arrive instead of
/// rejecting outright — see `crate::watcher`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiquidityReject {
    InsufficientLiquidity(u128),
    LpHeldByDeployer,
    LowSupplyInPool(u8),
}

impl LiquidityReject {
    pub fn reason(&self) -> String {
        match self {
            LiquidityReject::InsufficientLiquidity(w) => format!("insufficient liquidity: {w} wei"),
            LiquidityReject::LpHeldByDeployer => "LP held by deployer EOA and unlocked".to_string(),
            LiquidityReject::LowSupplyInPool(p) => format!("only {p}% of supply in pool"),
        }
    }
}

/// Returns Err(reject) on hard reject; see [`LiquidityReject`] for which
/// variant is retryable.
pub fn check_liquidity(c: &LiquidityCheck, cfg: &LiquidityConfig) -> Result<(), LiquidityReject> {
    if c.lp_holder_is_eoa_deployer {
        return Err(LiquidityReject::LpHeldByDeployer);
    }
    if c.pool_weth_wei < cfg.min_liq_wei {
        return Err(LiquidityReject::InsufficientLiquidity(c.pool_weth_wei));
    }
    if c.pool_token_supply_pct < cfg.min_pool_supply_pct {
        return Err(LiquidityReject::LowSupplyInPool(c.pool_token_supply_pct));
    }
    Ok(())
}
