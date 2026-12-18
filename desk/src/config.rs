use alloy::primitives::{address, Address};
use anyhow::{Context, Result};

const DEFAULT_DATABASE_URL: &str = "sqlite://desk.db";
const DEFAULT_SERVER_BIND: &str = "127.0.0.1:8083";
const DEFAULT_TREASURY: &str = "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D";
const DEFAULT_OPERATOR: &str = "0xb3905acfca9b3ec3ca0b9745b75e1e11fe4b65bc";
const DEFAULT_HELPER: &str = "0x7b513d9f4f876b6292c3a6d6eede21af31192dd1";
const DEFAULT_LIQUIDITY_LAUNCHER: &str = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0";
const DEFAULT_INSTANT_STRATEGY: &str = "0x23f8209572b4a1c2ad88a42749e830791fb027f1";
const DEFAULT_MULTICALL3: &str = "0xca11bde05977b3631167028862be2a173976ca11";
const DEFAULT_UNIVERSAL_ROUTER: &str = "0x8876789976dEcBfCbBbe364623C63652db8C0904";
const DEFAULT_PERMIT2: &str = "0x000000000022D473030F116dDee9F6B43aC78BA3";
const DEFAULT_LIFI_DIAMOND: &str = "0xb477751b76cf82d00a686a1232f5fcd772414af3";
const DEFAULT_LIFI_PERMIT2_PROXY: &str = "0x8eABB4E117fB70b346592e013855f6d825F50af1";
const DEFAULT_RELAY_DEPOSITORY: &str = "0x4cd00e387622c35bddb9b4c962c136462338bc31";
const DEFAULT_F70D: &str = "0xf70da97812cb96acdf810712aa562db8dfa3dbef";
const DEFAULT_PONS_V1_FACTORY: &str = "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb";
const DEFAULT_PONS_V2_FACTORY: &str = "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e";
const DEFAULT_PONS_V2_LAUNCH_DEPLOYER: &str = "0x3711cea4feade896c913c68f01eda97cb06d1a42";
const DEFAULT_ROUTER: &str = "0xcaf681a66d020601342297493863e78c959e5cb2";
const DEFAULT_WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
const DEFAULT_V3_FACTORY: &str = "0x1f7d7550b1b028f7571e69a784071f0205fd2efa";
const DEFAULT_POOL_MANAGER: &str = "0x8366a39cc670b4001a1121b8f6a443a643e40951";

pub const DAFC_NEVER_ARM: Address = address!("0xdafc3CA22992E08229885f59af0201C3DCFCc8F4");
pub const DISTRIBUTOR_BASE_NEVER_ARM: Address =
    address!("0x79FC35DB9F8Cf4A9D5b89dDF663f77eEe3CDc33a");
pub const RELAY_ROUTER_NEVER_ARM: Address = address!("0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f");
pub const PONS_LOCKER_NEVER_ARM: Address = address!("0x736d76699c26d0d966744cae304c000d471f7f35");
pub const ADA5_NEVER_ARM: Address = address!("0xada5bb90d0de0bd1b6f3938708f49295a8d1f7cb");
pub const ADD805_NEVER_ARM: Address = address!("0xadd805893787ce0e7d8dd40177b01e0418871e4d");

pub const SWEEP_NEVER_ARM: [Address; 5] = [
    address!("0x0936e77b7f2E3813AAD0399bBBB48632399cb8A6"),
    address!("0x397303944978b8fd23316904c7037d12d0799204"),
    address!("0x506077629e6117f6621b038d06cec3ec5f43995b"),
    address!("0x905Ef6052b349f5c6eeda6d09a37450d298578aa"),
    address!("0xBcB0Bc88280e88ac50108ad00307ecacae9f4A76"),
];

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
    pub swapper_v4: Address,
    pub pool_manager: Address,
    pub liquidity_launcher: Address,
    pub instant_strategy: Address,
    pub multicall3: Address,
    pub universal_router: Address,
    pub permit2: Address,
    pub lifi_diamond: Address,
    pub lifi_permit2_proxy: Address,
    pub relay_depository: Address,
    pub f70d: Address,
    pub pons_v1_factory: Address,
    pub pons_v2_factory: Address,
    pub pons_v2_launch_deployer: Address,
    pub router: Address,
    pub weth: Address,
    pub v3_factory: Address,
    pub desk_treasury: Address,
    pub desk_operator: Address,
    pub desk_helper: Option<Address>,
    pub server_bind: String,
    pub admin_token: String,
    pub relay_api_url: String,
    pub relay_api_key: String,
    pub relay_poll_secs: u64,
}

fn maybe_load_dotenv() {
    let skip = std::env::var("DESK_HOPPER_SKIP_DOTENV")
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
            alchemy_exec: first_env(&["ALCHEMY_EXEC", "SECOND_ALCHEMY_KEY"]),
            public_rpc: env_or("PUBLIC_RPC", ""),
            sequencer_rpc: env_or(
                "SEQUENCER_RPC",
                "https://sequencer.mainnet.chain.robinhood.com",
            ),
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
            multicall3: parse_address_with_default("MULTICALL3", DEFAULT_MULTICALL3)?,
            universal_router: parse_address_with_default(
                "UNIVERSAL_ROUTER",
                DEFAULT_UNIVERSAL_ROUTER,
            )?,
            permit2: parse_address_with_default("PERMIT2", DEFAULT_PERMIT2)?,
            lifi_diamond: parse_address_with_default("LIFI_DIAMOND", DEFAULT_LIFI_DIAMOND)?,
            lifi_permit2_proxy: parse_address_with_default(
                "LIFI_PERMIT2_PROXY",
                DEFAULT_LIFI_PERMIT2_PROXY,
            )?,
            relay_depository: parse_address_with_default(
                "RELAY_DEPOSITORY",
                DEFAULT_RELAY_DEPOSITORY,
            )?,
            f70d: parse_address_with_default("F70D", DEFAULT_F70D)?,
            pons_v1_factory: parse_address_with_default(
                "PONS_V1_FACTORY",
                DEFAULT_PONS_V1_FACTORY,
            )?,
            pons_v2_factory: parse_address_with_default(
                "PONS_V2_FACTORY",
                DEFAULT_PONS_V2_FACTORY,
            )?,
            pons_v2_launch_deployer: parse_address_with_default(
                "PONS_V2_LAUNCH_DEPLOYER",
                DEFAULT_PONS_V2_LAUNCH_DEPLOYER,
            )?,
            router: parse_address_with_default("UNISWAP_ROUTER", DEFAULT_ROUTER)?,
            weth: parse_address_with_default("WETH", DEFAULT_WETH)?,
            v3_factory: parse_address_with_default("V3_FACTORY", DEFAULT_V3_FACTORY)?,
            desk_treasury: parse_address_with_default("DESK_TREASURY", DEFAULT_TREASURY)?,
            desk_operator: parse_address_with_default("DESK_OPERATOR", DEFAULT_OPERATOR)?,
            desk_helper: parse_optional_seed("DESK_HELPER", DEFAULT_HELPER)?,
            server_bind: env_or("SERVER_BIND", DEFAULT_SERVER_BIND),
            admin_token: env_or("ADMIN_TOKEN", ""),
            relay_api_url: env_or("RELAY_API_URL", "https://api.relay.link"),
            relay_api_key: env_or("RELAY_API_KEY", ""),
            relay_poll_secs: env_or("RELAY_POLL_SECS", "2").parse().unwrap_or(2),
        })
    }
}

pub fn never_arm_book() -> Vec<Address> {
    let mut book = vec![
        DEFAULT_LIQUIDITY_LAUNCHER.parse().expect("launcher"),
        DEFAULT_INSTANT_STRATEGY.parse().expect("strategy"),
        DEFAULT_MULTICALL3.parse().expect("multicall3"),
        DEFAULT_UNIVERSAL_ROUTER.parse().expect("ur"),
        DEFAULT_PERMIT2.parse().expect("permit2"),
        DEFAULT_LIFI_DIAMOND.parse().expect("lifi"),
        DEFAULT_LIFI_PERMIT2_PROXY.parse().expect("permit2 proxy"),
        DEFAULT_RELAY_DEPOSITORY.parse().expect("relay"),
        DEFAULT_F70D.parse().expect("f70d"),
        DEFAULT_PONS_V1_FACTORY.parse().expect("pons v1"),
        DEFAULT_PONS_V2_FACTORY.parse().expect("pons v2"),
        DEFAULT_PONS_V2_LAUNCH_DEPLOYER
            .parse()
            .expect("pons v2 deployer"),
        DEFAULT_ROUTER.parse().expect("caf681"),
        DEFAULT_WETH.parse().expect("weth"),
        DEFAULT_V3_FACTORY.parse().expect("v3 factory"),
        DEFAULT_POOL_MANAGER.parse().expect("pool manager"),
        DAFC_NEVER_ARM,
        DISTRIBUTOR_BASE_NEVER_ARM,
        RELAY_ROUTER_NEVER_ARM,
        PONS_LOCKER_NEVER_ARM,
        ADA5_NEVER_ARM,
        ADD805_NEVER_ARM,
    ];
    book.extend(SWEEP_NEVER_ARM);
    book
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

fn parse_optional_seed(key: &str, default: &str) -> Result<Option<Address>> {
    match std::env::var(key) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse()
                    .map(Some)
                    .with_context(|| format!("{key} is not a valid address"))
            }
        }
        Err(_) => {
            if default.is_empty() {
                Ok(None)
            } else {
                default
                    .parse()
                    .map(Some)
                    .with_context(|| format!("{key} default is not a valid address"))
            }
        }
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

    const ENV_KEYS: &[&str] = &[
        "DESK_HOPPER_SKIP_DOTENV",
        "DATABASE_URL",
        "SEQUENCER_FEED_WS",
        "ALCHEMY_WS",
        "ALCHEMY_RPC",
        "ALCHEMY_EXEC",
        "SECOND_ALCHEMY_KEY",
        "PUBLIC_RPC",
        "SEQUENCER_RPC",
        "HOT_WALLET_KEYS",
        "HOT_WALLET_KEY",
        "SWAPPER_V4",
        "POOL_MANAGER",
        "LIQUIDITY_LAUNCHER",
        "INSTANT_STRATEGY",
        "MULTICALL3",
        "UNIVERSAL_ROUTER",
        "PERMIT2",
        "LIFI_DIAMOND",
        "LIFI_PERMIT2_PROXY",
        "RELAY_DEPOSITORY",
        "F70D",
        "PONS_V1_FACTORY",
        "PONS_V2_FACTORY",
        "PONS_V2_LAUNCH_DEPLOYER",
        "UNISWAP_ROUTER",
        "WETH",
        "V3_FACTORY",
        "DESK_TREASURY",
        "DESK_OPERATOR",
        "DESK_HELPER",
        "SERVER_BIND",
        "ADMIN_TOKEN",
        "RELAY_API_URL",
        "RELAY_API_KEY",
        "RELAY_POLL_SECS",
    ];

    #[test]
    fn config_bind_is_8083_and_seeds_parse() {
        let _guard = env_lock().lock().unwrap();
        let saved = save_env(ENV_KEYS);
        for key in ENV_KEYS {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("DESK_HOPPER_SKIP_DOTENV", "1");
        }

        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.server_bind, "127.0.0.1:8083");
        assert_eq!(
            format!("{:#x}", cfg.desk_treasury),
            "0xc715f67de7644ef7ba77e9255f1de86d7daab65d"
        );
        assert_eq!(
            format!("{:#x}", cfg.desk_operator),
            "0xb3905acfca9b3ec3ca0b9745b75e1e11fe4b65bc"
        );
        assert_eq!(
            format!("{:#x}", cfg.desk_helper.unwrap()),
            "0x7b513d9f4f876b6292c3a6d6eede21af31192dd1"
        );

        restore_env(saved);
    }

    #[test]
    fn from_env_maps_second_alchemy_key_to_alchemy_exec() {
        let _guard = env_lock().lock().unwrap();
        let keys = [
            "DESK_HOPPER_SKIP_DOTENV",
            "ALCHEMY_EXEC",
            "SECOND_ALCHEMY_KEY",
            "SEQUENCER_RPC",
        ];
        let saved = save_env(&keys);
        for key in keys {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("DESK_HOPPER_SKIP_DOTENV", "1");
            std::env::set_var("SECOND_ALCHEMY_KEY", "https://second-key.example/rpc");
        }
        let cfg = Config::from_env().unwrap();
        assert_eq!(cfg.alchemy_exec, "https://second-key.example/rpc");
        assert_eq!(
            cfg.sequencer_rpc,
            "https://sequencer.mainnet.chain.robinhood.com"
        );
        restore_env(saved);
    }

    #[test]
    fn empty_helper_env_is_none() {
        let _guard = env_lock().lock().unwrap();
        let saved = save_env(ENV_KEYS);
        for key in ENV_KEYS {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("DESK_HOPPER_SKIP_DOTENV", "1");
            std::env::set_var("DESK_HELPER", "");
        }

        let cfg = Config::from_env().unwrap();
        assert!(cfg.desk_helper.is_none());

        restore_env(saved);
    }

    #[test]
    fn hot_wallet_keys_split_and_fallback() {
        let _guard = env_lock().lock().unwrap();
        let saved = save_env(ENV_KEYS);
        for key in ENV_KEYS {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("DESK_HOPPER_SKIP_DOTENV", "1");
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

    #[test]
    fn never_arm_book_is_plumbing_not_seeds() {
        let book = never_arm_book();
        let f70d: Address = DEFAULT_F70D.parse().unwrap();
        let sweep: Address = "0x0936e77b7f2E3813AAD0399bBBB48632399cb8A6"
            .parse()
            .unwrap();
        let treasury: Address = DEFAULT_TREASURY.parse().unwrap();
        let operator: Address = DEFAULT_OPERATOR.parse().unwrap();
        let helper: Address = DEFAULT_HELPER.parse().unwrap();
        assert!(book.contains(&f70d));
        let add805: Address = "0xadd805893787ce0e7d8dd40177b01e0418871e4d"
            .parse()
            .unwrap();
        assert!(book.contains(&add805));
        assert!(book.contains(&DAFC_NEVER_ARM));
        assert!(book.contains(&DISTRIBUTOR_BASE_NEVER_ARM));
        assert!(book.contains(&sweep));
        assert!(book.contains(&RELAY_ROUTER_NEVER_ARM));
        assert!(book.contains(&PONS_LOCKER_NEVER_ARM));
        assert!(book.contains(&ADA5_NEVER_ARM));
        let permit2_proxy: Address = DEFAULT_LIFI_PERMIT2_PROXY.parse().unwrap();
        assert!(book.contains(&permit2_proxy));
        assert!(!book.contains(&treasury));
        assert!(!book.contains(&operator));
        assert!(!book.contains(&helper));
    }
}
