//! Manual live SELL-only (recovery variant of dust_trade, no re-buy). Sells
//! ~99.9% of whatever `token` balance the swapper actually holds on `pool` —
//! useful when a prior buy already landed (e.g. dust_trade's buy leg
//! succeeded but its sell leg was rejected) and you just need to close the
//! position out without spending more WETH on another buy. Requires
//! HOT_WALLET_KEY + SWAPPER_ADDRESS. Usage:
//!   cargo run --bin sell_dust -- <pool> <token> <weth_is_token0>
use alloy::primitives::Address;
use anyhow::{anyhow, Result};
use radar_core::chain::IERC20;
use radar_core::execution::executor::{execute_sell, NonceManager};
use radar_core::execution::wallet::HotWallet;

const WEI_PER_ETHER: f64 = 1e18;

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        anyhow::bail!("usage: sell_dust <pool> <token> <weth_is_token0>");
    }
    let pool: Address = args[1].parse()?;
    let token: Address = args[2].parse()?;
    let weth_is_token0: bool = args[3].parse()?;

    let hw = HotWallet::from_cfg(&cfg)?;
    let provider = hw.provider()?;
    let nonce = NonceManager::seed(&hw).await?;
    let swapper: Address = cfg
        .swapper_address
        .parse()
        .map_err(|_| anyhow!("SWAPPER_ADDRESS not set / invalid"))?;

    let erc = IERC20::new(token, &provider);
    let raw_balance = erc.balanceOf(swapper).call().await?._0;
    let actual_tokens = raw_balance.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETHER;
    if actual_tokens <= 0.0 {
        anyhow::bail!("swapper holds no {token} balance; nothing to sell");
    }
    // See dust_trade.rs's identical comment: leaves headroom against the
    // f64 round-trip in execute_sell so this never tries to oversell.
    let sell_amount = actual_tokens * 0.999;
    println!("wallet address: {}", hw.address);
    println!("actual on-chain balance={actual_tokens}; selling {sell_amount}");

    println!("SELL: submitting...");
    let sell = execute_sell(&cfg, &hw, &nonce, pool, token, weth_is_token0, sell_amount).await?;
    println!(
        "SELL tx={:?} weth_out={} gas_weth={:?}",
        sell.tx_hash, sell.weth, sell.gas_weth
    );
    Ok(())
}
