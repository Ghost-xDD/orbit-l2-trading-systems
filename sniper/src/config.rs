use alloy::primitives::Address;
use anyhow::{Context, Result};

const DEFAULT_DATABASE_URL: &str = "sqlite://sniper.db";
const DEFAULT_SERVER_BIND: &str = "127.0.0.1:8080";
const DEFAULT_LIQUIDITY_LAUNCHER: &str = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0";
const DEFAULT_INSTANT_STRATEGY: &str = "0x23f8209572b4a1c2ad88a42749e830791fb027f1";
const DEFAULT_POOL_MANAGER: &str = "0x8366a39cc670b4001a1121b8f6a443a643e40951";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub database_url: String,
    pub sequencer_feed_ws: String,
    pub alchemy_ws: String,
    pub alchemy_rpc: String,
    pub public_rpc: String,
    pub hot_wallet_key: String,
    pub hot_wallet_keys: Vec<String>,
    pub swapper_v4: Address,
    pub swapper_v4s: Vec<Address>,
    pub pool_manager: Address,
    pub liquidity_launcher: Address,
    pub instant_strategy: Address,
    pub server_bind: String,
    pub admin_token: String,
}

fn maybe_load_dotenv() {
    let skip = std::env::var("INSTANT_SNIPER_SKIP_DOTENV")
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
        let swapper_v4 = parse_optional_address("SWAPPER_V4")?;
        let swapper_v4s = match env_or("SWAPPER_V4S", "").as_str() {
            "" if swapper_v4.is_zero() => Vec::new(),
            "" => vec![swapper_v4],
            csv => parse_addresses_csv("SWAPPER_V4S", csv)?,
        };

        Ok(Self {
            database_url: env_or("DATABASE_URL", DEFAULT_DATABASE_URL),
            sequencer_feed_ws: env_or("SEQUENCER_FEED_WS", ""),
            alchemy_ws: env_or("ALCHEMY_WS", ""),
            alchemy_rpc: env_or("ALCHEMY_RPC", ""),
            public_rpc: env_or("PUBLIC_RPC", ""),
            hot_wallet_key,
            hot_wallet_keys,
            swapper_v4,
            swapper_v4s,
            pool_manager: parse_address_with_default("POOL_MANAGER", DEFAULT_POOL_MANAGER)?,
            liquidity_launcher: parse_address_with_default(
                "LIQUIDITY_LAUNCHER",
                DEFAULT_LIQUIDITY_LAUNCHER,
            )?,
            instant_strategy: parse_address_with_default(
                "INSTANT_STRATEGY",
                DEFAULT_INSTANT_STRATEGY,
            )?,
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

fn parse_optional_address(key: &str) -> Result<Address> {
    let Some(raw) = std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    else {
        return Ok(Address::ZERO);
    };
    raw.parse()
        .with_context(|| format!("{key} is not a valid address"))
}

fn parse_address_with_default(key: &str, default: &str) -> Result<Address> {
    env_or(key, default)
        .parse()
        .with_context(|| format!("{key} is not a valid address"))
}

fn parse_addresses_csv(key: &str, csv: &str) -> Result<Vec<Address>> {
    csv.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse()
                .with_context(|| format!("{key} contains an invalid address"))
        })
        .collect()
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
    fn from_env_uses_default_instant_addresses() {
        let _guard = env_lock().lock().unwrap();

        let keys = [
            "INSTANT_SNIPER_SKIP_DOTENV",
            "DATABASE_URL",
            "SEQUENCER_FEED_WS",
            "ALCHEMY_WS",
            "ALCHEMY_RPC",
            "PUBLIC_RPC",
            "HOT_WALLET_KEY",
            "HOT_WALLET_KEYS",
            "SWAPPER_V4",
            "SWAPPER_V4S",
            "POOL_MANAGER",
            "LIQUIDITY_LAUNCHER",
            "INSTANT_STRATEGY",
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
            std::env::set_var("INSTANT_SNIPER_SKIP_DOTENV", "1");
            std::env::set_var("SWAPPER_V4", "0x1111111111111111111111111111111111111111");
        }

        let cfg = Config::from_env().unwrap();

        assert_eq!(
            cfg.liquidity_launcher,
            "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
                .parse::<Address>()
                .unwrap()
        );
        assert_eq!(
            cfg.instant_strategy,
            "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
                .parse::<Address>()
                .unwrap()
        );
        assert_eq!(
            cfg.pool_manager,
            "0x8366a39cc670b4001a1121b8f6a443a643e40951"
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
