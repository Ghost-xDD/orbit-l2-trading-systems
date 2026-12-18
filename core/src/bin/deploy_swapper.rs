//! One-time RadarSwapper deploy (M3). Prints the deployed address to paste
//! into SWAPPER_ADDRESS. Requires HOT_WALLET_KEY (the deployer becomes owner).
use alloy::primitives::Address;
use anyhow::Result;
use radar_core::execution::wallet::{HotWallet, RadarSwapper};

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let hw = HotWallet::from_cfg(&cfg)?;
    let provider = hw.provider()?;
    let weth: Address = radar_core::detector::WETH.parse()?;
    println!("deploying RadarSwapper as owner {} ...", hw.address);
    let instance = RadarSwapper::deploy(&provider, weth).await?;
    println!("SWAPPER_ADDRESS={}", instance.address());
    Ok(())
}
