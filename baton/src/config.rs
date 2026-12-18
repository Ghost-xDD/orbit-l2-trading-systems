use anyhow::{Context, Result};
use std::fmt;

const DEFAULT_DATABASE_URL: &str = "sqlite://baton.db";
const DEFAULT_SERVER_BIND: &str = "127.0.0.1:8085";
const DEFAULT_BUY_SOL: &str = "0.05";
const DEFAULT_JITO_TIP_SOL: &str = "0.001";
const DEFAULT_HOP_MIN_SOL: &str = "50.0";
const DEFAULT_HOP_ALT_MIN_SOL: &str = "10.0";
const DEFAULT_HOP_FRAC: &str = "0.80";
const DEFAULT_DUST_SOL: &str = "1.0";
const DEFAULT_PENDING_TTL_SECS: &str = "120";
const DEFAULT_MAX_HOT: &str = "8";

#[derive(Clone)]
pub struct Config {
    pub server_bind: String,
    pub buy_sol: f64,
    pub jito_tip_sol: f64,
    pub hop_min_sol: f64,
    pub hop_alt_min_sol: f64,
    pub hop_frac: f64,
    pub dust_sol: f64,
    pub pending_ttl_secs: u64,
    pub max_hot: usize,
    pub baton_seed: Option<String>,
    pub yellowstone_endpoint: String,
    pub rpc_url: String,
    pub jito_block_engine: String,
    pub hot_wallet_key: String,
    pub database_url: String,
    pub admin_token: String,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("server_bind", &self.server_bind)
            .field("buy_sol", &self.buy_sol)
            .field("jito_tip_sol", &self.jito_tip_sol)
            .field("hop_min_sol", &self.hop_min_sol)
            .field("hop_alt_min_sol", &self.hop_alt_min_sol)
            .field("hop_frac", &self.hop_frac)
            .field("dust_sol", &self.dust_sol)
            .field("pending_ttl_secs", &self.pending_ttl_secs)
            .field("max_hot", &self.max_hot)
            .field("baton_seed", &self.baton_seed)
            .field("yellowstone_endpoint", &"[redacted]")
            .field("rpc_url", &"[redacted]")
            .field("jito_block_engine", &"[redacted]")
            .field("hot_wallet_key", &"[redacted]")
            .field("database_url", &self.database_url)
            .field("admin_token", &"[redacted]")
            .finish()
    }
}

fn maybe_load_dotenv() {
    let skip = std::env::var("BATON_SKIP_DOTENV")
        .ok()
        .is_some_and(|value| value == "1");
    if !skip {
        dotenvy::dotenv().ok();
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn env_parse<T>(key: &str, default: &str) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    env_or(key, default)
        .parse()
        .with_context(|| format!("{key} is not a valid number"))
}

fn env_optional(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self> {
        maybe_load_dotenv();
        Ok(Self {
            server_bind: env_or("SERVER_BIND", DEFAULT_SERVER_BIND),
            buy_sol: env_parse("BUY_SOL", DEFAULT_BUY_SOL)?,
            jito_tip_sol: env_parse("JITO_TIP_SOL", DEFAULT_JITO_TIP_SOL)?,
            hop_min_sol: env_parse("HOP_MIN_SOL", DEFAULT_HOP_MIN_SOL)?,
            hop_alt_min_sol: env_parse("HOP_ALT_MIN_SOL", DEFAULT_HOP_ALT_MIN_SOL)?,
            hop_frac: env_parse("HOP_FRAC", DEFAULT_HOP_FRAC)?,
            dust_sol: env_parse("DUST_SOL", DEFAULT_DUST_SOL)?,
            pending_ttl_secs: env_parse("PENDING_TTL_SECS", DEFAULT_PENDING_TTL_SECS)?,
            max_hot: env_parse("MAX_HOT", DEFAULT_MAX_HOT)?,
            baton_seed: env_optional("BATON_SEED"),
            yellowstone_endpoint: env_or("YELLOWSTONE_ENDPOINT", ""),
            rpc_url: env_or("RPC_URL", ""),
            jito_block_engine: env_or("JITO_BLOCK_ENGINE", ""),
            hot_wallet_key: env_or("HOT_WALLET_KEY", ""),
            database_url: env_or("DATABASE_URL", DEFAULT_DATABASE_URL),
            admin_token: env_or("ADMIN_TOKEN", ""),
        })
    }
}

pub fn lamports(sol: f64) -> u64 {
    assert!(
        sol.is_finite() && sol >= 0.0,
        "sol must be finite and ≥ 0, got {sol}"
    );
    (sol * 1_000_000_000.0).round() as u64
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
        "BATON_SKIP_DOTENV",
        "DATABASE_URL",
        "SERVER_BIND",
        "BUY_SOL",
        "JITO_TIP_SOL",
        "HOP_MIN_SOL",
        "HOP_ALT_MIN_SOL",
        "HOP_FRAC",
        "DUST_SOL",
        "PENDING_TTL_SECS",
        "MAX_HOT",
        "BATON_SEED",
        "YELLOWSTONE_ENDPOINT",
        "RPC_URL",
        "JITO_BLOCK_ENGINE",
        "HOT_WALLET_KEY",
        "ADMIN_TOKEN",
    ];

    fn sample_config() -> Config {
        Config {
            server_bind: "127.0.0.1:8085".into(),
            buy_sol: 0.05,
            jito_tip_sol: 0.001,
            hop_min_sol: 50.0,
            hop_alt_min_sol: 10.0,
            hop_frac: 0.80,
            dust_sol: 1.0,
            pending_ttl_secs: 120,
            max_hot: 8,
            baton_seed: None,
            yellowstone_endpoint: "https://secret-ys.example".into(),
            rpc_url: "https://secret-rpc.example".into(),
            jito_block_engine: "https://secret-jito.example".into(),
            hot_wallet_key: "secret-bytes".into(),
            database_url: "sqlite://baton.db".into(),
            admin_token: "bearer-secret".into(),
        }
    }

    #[test]
    fn default_bind_is_8085_and_buy_is_probe_sol() {
        let _guard = env_lock().lock().unwrap();
        let saved = save_env(ENV_KEYS);
        for key in ENV_KEYS {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("BATON_SKIP_DOTENV", "1");
        }

        let c = Config::from_env().unwrap();
        assert_eq!(c.server_bind, "127.0.0.1:8085");
        assert!((c.buy_sol - 0.05).abs() < 1e-12);
        assert!((c.jito_tip_sol - 0.001).abs() < 1e-12);
        assert!(c.baton_seed.is_none());
        assert!((c.hop_min_sol - 50.0).abs() < 1e-12);
        assert!((c.hop_alt_min_sol - 10.0).abs() < 1e-12);
        assert!((c.hop_frac - 0.80).abs() < 1e-12);
        assert!((c.dust_sol - 1.0).abs() < 1e-12);
        assert_eq!(c.pending_ttl_secs, 120);
        assert_eq!(c.max_hot, 8);

        restore_env(saved);
    }

    #[test]
    fn debug_redacts_hot_wallet_key() {
        let dbg = format!("{:?}", sample_config());
        assert!(!dbg.contains("secret-bytes"), "{dbg}");
        assert!(!dbg.contains("secret-ys"), "{dbg}");
        assert!(!dbg.contains("secret-rpc"), "{dbg}");
        assert!(!dbg.contains("secret-jito"), "{dbg}");
        assert!(!dbg.contains("bearer-secret"), "{dbg}");
        assert!(dbg.contains("hot_wallet_key"), "{dbg}");
    }

    #[test]
    fn lamports_converts_finite_non_negative_sol() {
        assert_eq!(lamports(0.0), 0);
        assert_eq!(lamports(0.5), 500_000_000);
        assert_eq!(lamports(1.0), 1_000_000_000);
        assert_eq!(lamports(50.0), 50_000_000_000);
        assert_eq!(lamports(0.001), 1_000_000);
    }

    #[test]
    fn lamports_rejects_non_finite_or_negative() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1] {
            let result = std::panic::catch_unwind(|| lamports(bad));
            assert!(result.is_err(), "lamports({bad}) should reject");
        }
    }
}
