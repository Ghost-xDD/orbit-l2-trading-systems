use alloy::primitives::Address;
use anyhow::{Context, Result};

const DEFAULT_DATABASE_URL: &str = "sqlite://dafc.db";
const DEFAULT_SERVER_BIND: &str = "127.0.0.1:8082";
const DEFAULT_DAFC: &str = "0xdafc3CA22992E08229885f59af0201C3DCFCc8F4";
const DEFAULT_DISTRIBUTOR_BASE: &str = "0x79FC35DB9F8Cf4A9D5b89dDF663f77eEe3CDc33a";
const DEFAULT_BASE_RPC: &str = "https://mainnet.base.org";
const DEFAULT_LIQUIDITY_LAUNCHER: &str = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0";
const DEFAULT_INSTANT_STRATEGY: &str = "0x23f8209572b4a1c2ad88a42749e830791fb027f1";
const DEFAULT_PONS_V1_FACTORY: &str = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb";
const DEFAULT_PONS_V2_FACTORY: &str = "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e";
const DEFAULT_ROUTER: &str = "0xcaf681a66d020601342297493863e78c959e5cb2";
const DEFAULT_WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
const DEFAULT_V3_FACTORY: &str = "0x1f7d7550b1b028f7571e69a784071f0205fd2efa";
const DEFAULT_RELAY_DEPOSITORY: &str = "0x4cd00e387622c35bddb9b4c962c136462338bc31";
const DEFAULT_POOL_MANAGER: &str = "0x8366a39cc670b4001a1121b8f6a443a643e40951";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub database_url: String,
    pub sequencer_feed_ws: String,
    pub alchemy_ws: String,
    pub alchemy_rpc: String,
    pub public_rpc: String,
    pub base_rpc: String,
    pub hot_wallet_keys: Vec<String>,
    pub swapper_v4: Address,
    pub pool_manager: Address,
    pub liquidity_launcher: Address,
    pub instant_strategy: Address,
    pub dafc: Address,
    pub distributor_base: Address,
    pub pons_v1_factory: Address,
    pub pons_v2_factory: Address,
    pub router: Address,
    pub weth: Address,
    pub v3_factory: Address,
    pub relay_depository: Address,
    pub server_bind: String,
    pub admin_token: String,
}

fn maybe_load_dotenv() {
    let skip = std::env::var("DAFC_HOPPER_SKIP_DOTENV")
        .ok()
        .is_some_and(|value| value == "1");
    if !skip {
        dotenvy::dotenv().ok();
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        maybe_load_dotenv();

        Ok(Self {
            database_url: env_or("DATABASE_URL", DEFAULT_DATABASE_URL),
            sequencer_feed_ws: env_or("SEQUENCER_FEED_WS", ""),
            alchemy_ws: env_or("ALCHEMY_WS", ""),
            alchemy_rpc: env_or("ALCHEMY_RPC", ""),
            public_rpc: env_or("PUBLIC_RPC", ""),
            base_rpc: env_or("BASE_RPC", DEFAULT_BASE_RPC),
            hot_wallet_keys: parse_hot_wallet_keys(),
            swapper_v4: parse_optional_address("SWAPPER_V4")?,
            pool_manager: parse_address_with_default("POOL_MANAGER", DEFAULT_POOL_MANAGER)?,
            liquidity_launcher: parse_address_with_default(
                "LIQUIDITY_LAUNCHER",
                DEFAULT_LIQUIDITY_LAUNCHER,
            )?,
            instant_strategy: parse_address_with_default(
                "INSTANT_STRATEGY",
                DEFAULT_INSTANT_STRATEGY,
            )?,
            dafc: parse_address_with_default("DAFC", DEFAULT_DAFC)?,
            distributor_base: parse_address_with_default(
                "DISTRIBUTOR_BASE",
                DEFAULT_DISTRIBUTOR_BASE,
            )?,
            pons_v1_factory: parse_address_with_default(
                "PONS_V1_FACTORY",
                DEFAULT_PONS_V1_FACTORY,
            )?,
            pons_v2_factory: parse_address_with_default(
                "PONS_V2_FACTORY",
                DEFAULT_PONS_V2_FACTORY,
            )?,
            router: parse_address_with_default("UNISWAP_ROUTER", DEFAULT_ROUTER)?,
            weth: parse_address_with_default("WETH", DEFAULT_WETH)?,
            v3_factory: parse_address_with_default("V3_FACTORY", DEFAULT_V3_FACTORY)?,
            relay_depository: parse_address_with_default(
                "RELAY_DEPOSITORY",
                DEFAULT_RELAY_DEPOSITORY,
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

fn parse_hot_wallet_keys() -> Vec<String> {
    let keys = env_or("HOT_WALLET_KEYS", "");
    if !keys.is_empty() {
        return keys
            .split(',')
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .collect();
    }
    let single = env_or("HOT_WALLET_KEY", "");
    if single.is_empty() {
        Vec::new()
    } else {
        vec![single]
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn save_env(keys: &[&str]) -> Vec<(String, Option<String>)> {
        keys.iter()
            .map(|key| ((*key).to_owned(), std::env::var(key).ok()))
            .collect()
    }

    fn restore_env(saved: Vec<(String, Option<String>)>) {
        for (key, value) in saved {
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }

    #[test]
    fn from_env_defaults_bind_8082_and_dafc() {
        let _guard = env_lock().lock().unwrap();

        let keys = [
            "DAFC_HOPPER_SKIP_DOTENV",
            "DATABASE_URL",
            "SEQUENCER_FEED_WS",
            "ALCHEMY_WS",
            "ALCHEMY_RPC",
            "PUBLIC_RPC",
            "BASE_RPC",
            "HOT_WALLET_KEYS",
            "HOT_WALLET_KEY",
            "SWAPPER_V4",
            "POOL_MANAGER",
            "LIQUIDITY_LAUNCHER",
            "INSTANT_STRATEGY",
            "DAFC",
            "DISTRIBUTOR_BASE",
            "PONS_V1_FACTORY",
            "PONS_V2_FACTORY",
            "UNISWAP_ROUTER",
            "WETH",
            "V3_FACTORY",
            "RELAY_DEPOSITORY",
            "SERVER_BIND",
            "ADMIN_TOKEN",
        ];
        let saved = save_env(&keys);

        for key in &keys {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("DAFC_HOPPER_SKIP_DOTENV", "1");
        }

        let c = Config::from_env().unwrap();
        assert_eq!(c.server_bind, "127.0.0.1:8082");
        assert_eq!(c.base_rpc, "https://mainnet.base.org");
        assert_eq!(
            c.dafc,
            "0xdafc3CA22992E08229885f59af0201C3DCFCc8F4"
                .parse::<Address>()
                .unwrap()
        );

        restore_env(saved);
    }

    #[test]
    fn hot_wallet_keys_split_and_fallback() {
        let _guard = env_lock().lock().unwrap();

        let keys = [
            "DAFC_HOPPER_SKIP_DOTENV",
            "HOT_WALLET_KEYS",
            "HOT_WALLET_KEY",
        ];
        let saved = save_env(&keys);

        for key in &keys {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("DAFC_HOPPER_SKIP_DOTENV", "1");
            std::env::set_var("HOT_WALLET_KEYS", "0xaaa,0xbbb");
        }

        let c = Config::from_env().unwrap();
        assert_eq!(c.hot_wallet_keys.len(), 2);
        assert_eq!(c.hot_wallet_keys[0], "0xaaa");
        assert_eq!(c.hot_wallet_keys[1], "0xbbb");

        unsafe {
            std::env::remove_var("HOT_WALLET_KEYS");
            std::env::set_var("HOT_WALLET_KEY", "0xccc");
        }

        let c = Config::from_env().unwrap();
        assert_eq!(c.hot_wallet_keys, vec!["0xccc".to_owned()]);

        restore_env(saved);
    }
}
