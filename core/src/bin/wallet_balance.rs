//! Read-only balance check for the configured hot wallet and (if set) the
//! V3 / V4 swappers: native ETH + WETH. No key exposure — only derived
//! addresses are printed. Requires HOT_WALLET_KEY. Usage:
//!   cargo run --bin wallet_balance
//!
//! Thin CLI wrapper over `execution::wallet::read_eth_weth_balance` — the
//! same helper backs `GET /wallet/balance` on the core HTTP server.
use alloy::primitives::Address;
use anyhow::Result;
use radar_core::execution::wallet::{read_eth_weth_balance, HotWallet};

async fn print_balances(label: &str, rpc_url: &str, weth: Address, addr: Address) -> Result<()> {
    let (eth, weth_bal) = read_eth_weth_balance(rpc_url, weth, addr).await?;
    println!("{label} {addr}");
    println!("  ETH:  ~{eth:.6}");
    println!("  WETH: ~{weth_bal:.6}");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = radar_core::config::Config::from_env()?;
    let hw = HotWallet::from_cfg(&cfg)?;
    let weth: Address = radar_core::detector::WETH.parse()?;

    print_balances("hot wallet ", &hw.rpc_url, weth, hw.address).await?;

    if !cfg.swapper_address.trim().is_empty() {
        if let Ok(swapper) = cfg.swapper_address.parse::<Address>() {
            print_balances("V3 swapper", &hw.rpc_url, weth, swapper).await?;
        } else {
            println!(
                "SWAPPER_ADDRESS is set but not a valid address: {}",
                cfg.swapper_address
            );
        }
    } else {
        println!("SWAPPER_ADDRESS not set — no V3 swapper configured.");
    }

    if !cfg.swapper_v4_address.trim().is_empty() {
        if let Ok(swapper) = cfg.swapper_v4_address.parse::<Address>() {
            print_balances("V4 swapper", &hw.rpc_url, weth, swapper).await?;
        } else {
            println!(
                "SWAPPER_V4_ADDRESS is set but not a valid address: {}",
                cfg.swapper_v4_address
            );
        }
    } else {
        println!("SWAPPER_V4_ADDRESS not set — no V4 swapper configured.");
    }

    Ok(())
}
