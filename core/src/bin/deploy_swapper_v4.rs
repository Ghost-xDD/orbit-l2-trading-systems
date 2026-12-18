//! One-time RadarSwapperV4 deploy (2026-07-26 plan Phase 2). Prints the
//! deployed address to paste into SWAPPER_V4_ADDRESS. Requires
//! HOT_WALLET_KEY (the deployer becomes owner) and V4_POOL_MANAGER (baked
//! into the constructor as an immutable). Deploying now — ahead of any
//! live V4 execution path actually being wired — is deliberate: it turns
//! "go live" into flipping `COPY_ALLOW_V4`/an admin toggle later, not a new
//! deploy + address rollout at that point.
use alloy::primitives::Address;
use anyhow::{anyhow, Result};
use radar_core::execution::wallet::{HotWallet, RadarSwapperV4};

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let pool_manager = radar_core::venues::parse_pool_manager(&cfg).ok_or_else(|| {
        anyhow!("V4_POOL_MANAGER not set/invalid; refusing to deploy with no PoolManager")
    })?;
    let hw = HotWallet::from_cfg(&cfg)?;
    let provider = hw.provider()?;
    println!(
        "deploying RadarSwapperV4 as owner {} (poolManager {}) ...",
        hw.address, pool_manager
    );
    let instance = RadarSwapperV4::deploy(&provider, pool_manager).await?;
    let deployed: Address = *instance.address();
    println!("SWAPPER_V4_ADDRESS={deployed}");
    Ok(())
}
