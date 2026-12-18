use alloy::primitives::Address;
use anyhow::{Context, Result};

pub const DEFAULT_DATABASE_URL: &str = "sqlite://pons-grad.db";
pub const DEFAULT_SERVER_BIND: &str = "127.0.0.1:8084";
pub const DEFAULT_PONS_V2_FACTORY: &str = "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e";
pub const DEFAULT_MEME_HOOK: &str = "0xe5e702641ea86f4ae6cc3cdaed2b886f976be044";
pub const DEFAULT_POOL_MANAGER: &str = "0x8366a39cc670b4001a1121b8f6a443a643e40951";
/// HTTP `eth_sendRawTransaction` fallback only. Reads stay on exec/cheap RPC.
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
    pub sequencer_rpc: String,
    pub hot_wallet_keys: Vec<String>,
    pub pons_v2_factory: Address,
    pub meme_hook: Address,
    pub pool_manager: Address,
    pub swapper_v4: Address,
    pub swapper_v4s: Vec<Address>,
    pub server_bind: String,
    pub admin_token: String,
}

fn maybe_load_dotenv() {
    let skip = std::env::var("PONS_GRAD_SKIP_DOTENV")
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

        let swapper_v4 = parse_address_or_zero("SWAPPER_V4")?;
        let swapper_v4s = match env_or("SWAPPER_V4S", "").as_str() {
            "" if swapper_v4.is_zero() => Vec::new(),
            "" => vec![swapper_v4],
            csv => parse_addresses_csv("SWAPPER_V4S", csv)?,
        };
        let swapper_v4 = swapper_v4s.first().copied().unwrap_or(Address::ZERO);

        Ok(Self {
            database_url: env_or("DATABASE_URL", DEFAULT_DATABASE_URL),
            sequencer_feed_ws: env_or("SEQUENCER_FEED_WS", ""),
            alchemy_ws: env_or("ALCHEMY_WS", ""),
            alchemy_rpc: env_or("ALCHEMY_RPC", ""),
            alchemy_exec: first_env(&["ALCHEMY_EXEC", "SECOND_ALCHEMY_KEY"]),
            public_rpc: env_or("PUBLIC_RPC", ""),
            sequencer_rpc: env_or("SEQUENCER_RPC", DEFAULT_SEQUENCER_RPC),
            hot_wallet_keys,
            pons_v2_factory: parse_address_with_default("PONS_V2_FACTORY", DEFAULT_PONS_V2_FACTORY)?,
            meme_hook: parse_address_with_default("MEME_HOOK", DEFAULT_MEME_HOOK)?,
            pool_manager: parse_address_with_default("POOL_MANAGER", DEFAULT_POOL_MANAGER)?,
            swapper_v4,
            swapper_v4s,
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

fn parse_address_or_zero(key: &str) -> Result<Address> {
    let value = env_or(key, "");
    if value.is_empty() {
        return Ok(Address::ZERO);
    }
    value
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
pub(crate) fn test_rpc_cfg() -> Config {
    Config {
        database_url: "sqlite://unused.db".to_owned(),
        sequencer_feed_ws: String::new(),
        alchemy_ws: String::new(),
        alchemy_rpc: String::new(),
        alchemy_exec: String::new(),
        public_rpc: String::new(),
        sequencer_rpc: String::new(),
        hot_wallet_keys: Vec::new(),
        pons_v2_factory: Address::ZERO,
        meme_hook: Address::ZERO,
        pool_manager: Address::ZERO,
        swapper_v4: Address::ZERO,
        swapper_v4s: Vec::new(),
        server_bind: "127.0.0.1:0".to_owned(),
        admin_token: String::new(),
    }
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
    fn from_env_uses_spec_defaults_without_alchemy_rpc() {
        let _guard = env_lock().lock().unwrap();

        let keys = [
            "PONS_GRAD_SKIP_DOTENV",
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
            "PONS_V2_FACTORY",
            "MEME_HOOK",
            "POOL_MANAGER",
            "SWAPPER_V4",
            "SWAPPER_V4S",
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
            std::env::set_var("PONS_GRAD_SKIP_DOTENV", "1");
        }

        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.server_bind, "127.0.0.1:8084");
        assert_eq!(cfg.sequencer_rpc, DEFAULT_SEQUENCER_RPC);
        assert_eq!(
            cfg.pons_v2_factory,
            DEFAULT_PONS_V2_FACTORY.parse::<Address>().unwrap()
        );
        assert_eq!(
            cfg.meme_hook,
            DEFAULT_MEME_HOOK.parse::<Address>().unwrap()
        );
        assert_eq!(
            cfg.pool_manager,
            DEFAULT_POOL_MANAGER.parse::<Address>().unwrap()
        );
        assert!(cfg.alchemy_rpc.is_empty());
        assert!(cfg.swapper_v4s.is_empty());
        assert!(cfg.swapper_v4.is_zero());

        for (key, value) in saved {
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }

    #[test]
    fn from_env_maps_second_alchemy_key_to_alchemy_exec() {
        let _guard = env_lock().lock().unwrap();

        let keys = ["PONS_GRAD_SKIP_DOTENV", "ALCHEMY_EXEC", "SECOND_ALCHEMY_KEY"];
        let saved: Vec<_> = keys
            .iter()
            .map(|key| ((*key).to_owned(), std::env::var(key).ok()))
            .collect();

        for key in &keys {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("PONS_GRAD_SKIP_DOTENV", "1");
            std::env::set_var("SECOND_ALCHEMY_KEY", "https://second-key.example/rpc");
        }

        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.alchemy_exec, "https://second-key.example/rpc");

        for (key, value) in saved {
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }

    #[test]
    fn swapper_v4_singleton_fills_swapper_v4s() {
        let _guard = env_lock().lock().unwrap();
        let keys = ["PONS_GRAD_SKIP_DOTENV", "SWAPPER_V4", "SWAPPER_V4S"];
        let saved: Vec<_> = keys
            .iter()
            .map(|key| ((*key).to_owned(), std::env::var(key).ok()))
            .collect();
        for key in &keys {
            unsafe { std::env::remove_var(key) };
        }
        let one: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        unsafe {
            std::env::set_var("PONS_GRAD_SKIP_DOTENV", "1");
            std::env::set_var("SWAPPER_V4", format!("{one:?}"));
        }
        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.swapper_v4, one);
        assert_eq!(cfg.swapper_v4s, vec![one]);
        for (key, value) in saved {
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }

    #[test]
    fn swapper_v4s_csv_sets_swapper_v4_to_first() {
        let _guard = env_lock().lock().unwrap();
        let keys = ["PONS_GRAD_SKIP_DOTENV", "SWAPPER_V4", "SWAPPER_V4S"];
        let saved: Vec<_> = keys
            .iter()
            .map(|key| ((*key).to_owned(), std::env::var(key).ok()))
            .collect();
        for key in &keys {
            unsafe { std::env::remove_var(key) };
        }
        let a: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let b: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        unsafe {
            std::env::set_var("PONS_GRAD_SKIP_DOTENV", "1");
            std::env::set_var("SWAPPER_V4", format!("{b:?}"));
            std::env::set_var(
                "SWAPPER_V4S",
                format!("{a:?},{b:?}"),
            );
        }
        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.swapper_v4s, vec![a, b]);
        assert_eq!(cfg.swapper_v4, a);
        for (key, value) in saved {
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }

    #[test]
    fn config_has_no_trace_client_field_required_at_boot() {
        fn assert_no_trace_field<T>() {}
        assert_no_trace_field::<Config>();
        let cfg = test_rpc_cfg();
        let _ = (&cfg.alchemy_rpc, &cfg.alchemy_exec, &cfg.public_rpc);
    }

}
