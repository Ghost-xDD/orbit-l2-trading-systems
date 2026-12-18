use alloy::primitives::Address;
use anyhow::{Context, Result};

const DEFAULT_DATABASE_URL: &str = "sqlite://pump.db";
const DEFAULT_SERVER_BIND: &str = "127.0.0.1:8081";
const DEFAULT_ROUTER: &str = "0xcaf681a66d020601342297493863e78c959e5cb2";
const DEFAULT_WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
const DEFAULT_V3_FACTORY: &str = "0x1f7d7550b1b028f7571e69a784071f0205fd2efa";
/// HTTP `eth_sendRawTransaction` only. Reads stay on Alchemy/public RPC.
pub const DEFAULT_SEQUENCER_RPC: &str = "https://sequencer.mainnet.chain.robinhood.com";
/// Robinhood Chain. Used when signing locally so the sequencer is never asked for `eth_chainId`.
pub const ROBINHOOD_CHAIN_ID: u64 = 4663;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub database_url: String,
    pub sequencer_feed_ws: String,
    pub alchemy_ws: String,
    pub alchemy_rpc: String,
    pub alchemy_exec: String,
    pub public_rpc: String,
    /// Send-only sequencer HTTP. Empty falls back to the read RPC.
    pub sequencer_rpc: String,
    pub hot_wallet_key: String,
    pub hot_wallet_keys: Vec<String>,
    pub router: Address,
    pub weth: Address,
    pub v3_factory: Address,
    pub server_bind: String,
    pub admin_token: String,
}

fn maybe_load_dotenv() {
    let skip = std::env::var("DORMANT_PUMP_SKIP_DOTENV")
        .ok()
        .is_some_and(|value| value == "1");
    if !skip {
        dotenvy::dotenv().ok();
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        maybe_load_dotenv();
        let hot_wallet_key = env_or("HOT_WALLET_KEY", "");
        let hot_wallet_keys = match env_or("HOT_WALLET_KEYS", "").as_str() {
            "" if hot_wallet_key.is_empty() => Vec::new(),
            "" => crate::wallet::parse_keys(&hot_wallet_key)?,
            csv => crate::wallet::parse_keys(csv)?,
        };

        Ok(Self {
            database_url: env_or("DATABASE_URL", DEFAULT_DATABASE_URL),
            sequencer_feed_ws: env_or("SEQUENCER_FEED_WS", ""),
            alchemy_ws: env_or("ALCHEMY_WS", ""),
            alchemy_rpc: env_or("ALCHEMY_RPC", ""),
            alchemy_exec: first_env(&["ALCHEMY_EXEC", "SECOND_ALCHEMY_KEY"]),
            public_rpc: env_or("PUBLIC_RPC", ""),
            sequencer_rpc: env_or("SEQUENCER_RPC", DEFAULT_SEQUENCER_RPC),
            hot_wallet_key,
            hot_wallet_keys,
            router: parse_address_with_default("UNISWAP_ROUTER", DEFAULT_ROUTER)?,
            weth: parse_address_with_default("WETH", DEFAULT_WETH)?,
            v3_factory: parse_address_with_default("V3_FACTORY", DEFAULT_V3_FACTORY)?,
            server_bind: env_or("SERVER_BIND", DEFAULT_SERVER_BIND),
            admin_token: env_or("ADMIN_TOKEN", ""),
        })
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn first_env(keys: &[&str]) -> String {
    for key in keys {
        let value = env_or(key, "");
        if !value.is_empty() {
            return value;
        }
    }
    String::new()
}

fn parse_address_with_default(key: &str, default: &str) -> Result<Address> {
    env_or(key, default)
        .parse()
        .with_context(|| format!("{key} is not a valid address"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn from_env_uses_default_router_and_bind() {
        let _guard = env_lock().lock().unwrap();

        let keys = [
            "DORMANT_PUMP_SKIP_DOTENV",
            "DATABASE_URL",
            "SEQUENCER_FEED_WS",
            "ALCHEMY_WS",
            "ALCHEMY_EXEC",
            "SECOND_ALCHEMY_KEY",
            "ALCHEMY_RPC",
            "PUBLIC_RPC",
            "SEQUENCER_RPC",
            "HOT_WALLET_KEY",
            "HOT_WALLET_KEYS",
            "UNISWAP_ROUTER",
            "WETH",
            "V3_FACTORY",
            "SERVER_BIND",
            "ADMIN_TOKEN",
        ];
        let saved: Vec<_> = keys
            .iter()
            .map(|key| ((*key).to_owned(), std::env::var(key).ok()))
            .collect();

        for key in &keys {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("DORMANT_PUMP_SKIP_DOTENV", "1");
        }

        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.server_bind, "127.0.0.1:8081");
        assert_eq!(cfg.sequencer_rpc, DEFAULT_SEQUENCER_RPC);
        assert_eq!(
            cfg.router,
            "0xcaf681a66d020601342297493863e78c959e5cb2"
                .parse::<Address>()
                .unwrap()
        );

        for (key, value) in saved {
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }
}
