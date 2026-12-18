//! One-time RadarSwapperV2 deploy. Prints the deployed address to paste into
//! SWAPPER_V2_ADDRESS. Requires HOT_WALLET_KEY (the deployer becomes owner).
//! Deploying ahead of flipping `copy_allow_v2` is deliberate: going live later
//! is an admin-dashboard toggle against an address that already exists.
use alloy::primitives::Address;
use anyhow::Result;
use radar_core::execution::wallet::{HotWallet, RadarSwapperV2};

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let hw = HotWallet::from_cfg(&cfg)?;
    let provider = hw.provider()?;
    let weth: Address = radar_core::detector::WETH.parse()?;
    println!("deploying RadarSwapperV2 as owner {} ...", hw.address);
    let instance = RadarSwapperV2::deploy(&provider, weth).await?;
    println!("SWAPPER_V2_ADDRESS={}", instance.address());
    Ok(())
}
