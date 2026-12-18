//! Read-only chain tx-semantics probe (M3 Task 3.0). No key, no sends.
//! Answers: EIP-1559 vs legacy? chain id? current gas price? — so the
//! executor's tx-type + replacement logic (3.3) is built on fact, not guess.
use alloy::providers::{Provider, ProviderBuilder};
use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let rpc = radar_core::execution::pick_rpc(&cfg);
    let provider = ProviderBuilder::new().on_http(rpc.parse()?);

    let chain_id = provider.get_chain_id().await?;
    let bn = provider.get_block_number().await?;
    let blk = provider
        .get_block_by_number(bn.into(), false)
        .await?
        .expect("latest block");
    let base_fee = blk.header.base_fee_per_gas;
    let gas_price = provider.get_gas_price().await?;

    println!("chain_id        = {chain_id}");
    println!("latest_block    = {bn}");
    println!("base_fee_per_gas= {base_fee:?}  (Some => EIP-1559 supported; None => legacy)");
    println!("eth_gasPrice    = {gas_price} wei");
    match provider.get_max_priority_fee_per_gas().await {
        Ok(tip) => println!("max_priority_fee= {tip} wei  (1559 tip supported)"),
        Err(e) => println!("max_priority_fee= unsupported ({e})  (legacy-only likely)"),
    }
    Ok(())
}
