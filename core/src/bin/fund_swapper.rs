//! Fund + wrap RadarSwapper working capital (M3 milestone-gate helper).
//! Sends `amount_wei` of ETH from the hot wallet to SWAPPER_ADDRESS, then
//! calls the swapper's own (owner-only) `wrap()` to convert that ETH into
//! WETH held by the contract — the two manual steps the M3 plan's "Step 8"
//! otherwise left as an ad-hoc script. Requires HOT_WALLET_KEY +
//! SWAPPER_ADDRESS. Usage:
//!   cargo run --bin fund_swapper -- <amount_wei>
use alloy::primitives::{Address, U256};
use alloy::providers::Provider;
use alloy::rpc::types::TransactionRequest;
use anyhow::{anyhow, Result};
use radar_core::execution::wallet::{HotWallet, RadarSwapper};

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        anyhow::bail!("usage: fund_swapper <amount_wei>");
    }
    let amount: u128 = args[1].parse()?;

    let hw = HotWallet::from_cfg(&cfg)?;
    let provider = hw.provider()?;
    let swapper: Address = cfg
        .swapper_address
        .parse()
        .map_err(|_| anyhow!("SWAPPER_ADDRESS not set / invalid"))?;

    println!("wallet:  {}", hw.address);
    println!("swapper: {swapper}");

    println!("sending {amount} wei ETH to swapper...");
    let tx = TransactionRequest::default()
        .to(swapper)
        .value(U256::from(amount));
    let pending = provider.send_transaction(tx).await?;
    let receipt = pending.get_receipt().await?;
    if !receipt.status() {
        anyhow::bail!(
            "ETH transfer to swapper reverted: {}",
            receipt.transaction_hash
        );
    }
    println!("sent, tx={:?}", receipt.transaction_hash);

    println!("wrapping {amount} wei into WETH...");
    let contract = RadarSwapper::new(swapper, &provider);
    let call = contract.wrap(U256::from(amount));
    let pending = call.send().await?;
    let receipt = pending.get_receipt().await?;
    if !receipt.status() {
        anyhow::bail!("wrap() reverted: {}", receipt.transaction_hash);
    }
    println!("wrapped, tx={:?}", receipt.transaction_hash);
    println!("swapper now holds {amount} wei of WETH working capital.");
    Ok(())
}
