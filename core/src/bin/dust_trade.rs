//! Manual live dust round-trip (M3 milestone gate). Buys and sells a known-
//! clean fixture on the real chain with a small real amount, so a human
//! operator can verify the executor's send/receipt/gas-accounting path
//! before trusting it with anything bigger. Requires HOT_WALLET_KEY +
//! SWAPPER_ADDRESS (and the swapper must already hold enough wrapped WETH —
//! this tool does not wrap for you; run `fund_swapper` first). Usage:
//!   cargo run --bin dust_trade -- <pool> <token> <weth_is_token0> <weth_in_wei>
use alloy::primitives::Address;
use anyhow::{anyhow, Result};
use radar_core::chain::IERC20;
use radar_core::execution::executor::{execute_buy, execute_sell, NonceManager};
use radar_core::execution::wallet::HotWallet;

const WEI_PER_ETHER: f64 = 1e18;

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        anyhow::bail!("usage: dust_trade <pool> <token> <weth_is_token0> <weth_in_wei>");
    }
    let pool: Address = args[1].parse()?;
    let token: Address = args[2].parse()?;
    let weth_is_token0: bool = args[3].parse()?;
    let weth_in_wei: u128 = args[4].parse()?;

    let hw = HotWallet::from_cfg(&cfg)?;
    let provider = hw.provider()?;
    let nonce = NonceManager::seed(&hw).await?;
    let swapper: Address = cfg
        .swapper_address
        .parse()
        .map_err(|_| anyhow!("SWAPPER_ADDRESS not set / invalid"))?;

    println!("wallet address: {}", hw.address);
    println!("BUY: submitting...");
    let buy = execute_buy(&cfg, &hw, &nonce, pool, token, weth_is_token0, weth_in_wei).await?;
    println!(
        "BUY  tx={:?} tokens(estimate)={} gas_weth={:?}",
        buy.tx_hash, buy.tokens, buy.gas_weth
    );

    // `buy.tokens` is a pre-send mark-derived ESTIMATE (see execute_buy's doc
    // comment), not what the swapper actually received. A fee-on-transfer /
    // tax token can land meaningfully fewer tokens than that estimate —
    // selling the estimate then trips the token contract's own balance
    // check (a "SafeMath: subtraction overflow"-style revert) before the tx
    // even broadcasts. Read the real on-chain balance and sell that instead.
    let erc = IERC20::new(token, &provider);
    let raw_balance = erc.balanceOf(swapper).call().await?._0;
    let actual_tokens = raw_balance.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETHER;
    // `execute_sell` round-trips this back through an f64->wei conversion,
    // which (at ~25-significant-digit balances vs. f64's ~15-17) could round
    // UP by a wei-scale sliver relative to the exact on-chain balance and
    // trip the same insufficient-balance revert. Selling 99.9% of the real
    // balance leaves comfortable headroom against that; the sub-0.1% left
    // behind is dust, which is the point of this tool.
    let sell_amount = actual_tokens * 0.999;
    println!(
        "actual on-chain balance={actual_tokens} (estimate was {}); selling {sell_amount}",
        buy.tokens
    );

    println!("SELL: submitting...");
    let sell = execute_sell(&cfg, &hw, &nonce, pool, token, weth_is_token0, sell_amount).await?;
    println!(
        "SELL tx={:?} weth_out={} gas_weth={:?}",
        sell.tx_hash, sell.weth, sell.gas_weth
    );

    Ok(())
}
