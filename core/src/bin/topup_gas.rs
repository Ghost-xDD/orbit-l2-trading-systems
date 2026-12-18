//! Move gas funds from the swapper's WETH working capital to the hot wallet
//! as native ETH: `sweepWeth(amount, hot_wallet)` on the swapper, then
//! `WETH.withdraw(amount)` called *by the hot wallet itself* (WETH9's
//! withdraw() always pays out to msg.sender, so this second call both
//! unwraps and delivers the ETH to the hot wallet in one step). Local-only
//! by design: reads HOT_WALLET_KEY from the operator's own .env and signs
//! from this machine, so the key is never pulled onto / typed into the AWS
//! box for a one-off gas top-up. Requires HOT_WALLET_KEY + SWAPPER_ADDRESS.
//! Usage:
//!   cargo run --bin topup_gas -- <amount_wei>
use alloy::primitives::{Address, U256};
use alloy::sol;
use anyhow::{anyhow, Result};
use radar_core::execution::wallet::{HotWallet, RadarSwapper};

sol! {
    #[sol(rpc)]
    interface IWETH {
        function withdraw(uint256 wad) external;
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        anyhow::bail!("usage: topup_gas <amount_wei>");
    }
    let amount: u128 = args[1].parse()?;

    let hw = HotWallet::from_cfg(&cfg)?;
    let provider = hw.provider()?;
    let swapper: Address = cfg
        .swapper_address
        .parse()
        .map_err(|_| anyhow!("SWAPPER_ADDRESS not set / invalid"))?;
    let weth: Address = radar_core::detector::WETH.parse()?;

    println!("wallet:  {}", hw.address);
    println!("swapper: {swapper}");
    println!("amount:  {amount} wei (~{:.6} WETH)", amount as f64 / 1e18);

    println!("sweeping {amount} wei WETH from swapper to hot wallet...");
    let swapper_contract = RadarSwapper::new(swapper, &provider);
    let call = swapper_contract.sweepWeth(U256::from(amount), hw.address);
    let pending = call.send().await?;
    let receipt = pending.get_receipt().await?;
    if !receipt.status() {
        anyhow::bail!("sweepWeth() reverted: {}", receipt.transaction_hash);
    }
    println!("swept, tx={:?}", receipt.transaction_hash);

    println!("unwrapping {amount} wei WETH into native ETH...");
    let weth_contract = IWETH::new(weth, &provider);
    let call = weth_contract.withdraw(U256::from(amount));
    let pending = call.send().await?;
    let receipt = pending.get_receipt().await?;
    if !receipt.status() {
        anyhow::bail!("WETH withdraw() reverted: {}", receipt.transaction_hash);
    }
    println!("unwrapped, tx={:?}", receipt.transaction_hash);
    println!("hot wallet now holds {amount} additional wei of native ETH for gas.");
    Ok(())
}
