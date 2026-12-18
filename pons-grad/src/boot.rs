use crate::config::Config;
use crate::runtime::RuntimeState;
use crate::wallet::WalletPool;
use std::sync::Arc;

pub fn force_boot_disarmed(runtime: &RuntimeState) {
    runtime.set_armed(false);
}

pub fn apply_operator_defaults(runtime: &RuntimeState, defaults: crate::store::OperatorDefaults) {
    runtime.set_size_eth(defaults.size_eth);
    runtime.set_gas_gwei(defaults.gas_gwei);
}

pub fn keys_present(cfg: &Config) -> bool {
    !cfg.hot_wallet_keys.is_empty()
}

pub async fn maybe_wallet_pool(cfg: &Config) -> Option<Arc<WalletPool>> {
    if !keys_present(cfg) {
        tracing::warn!("HOT_WALLET_KEYS unset; buys disabled");
        return None;
    }
    match WalletPool::from_env(cfg).await {
        Ok(pool) => Some(pool),
        Err(error) => {
            tracing::warn!(error = %error, role = "wallet", "wallet pool unavailable; buys disabled");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_rpc_cfg;
    use crate::runtime::RuntimeState;

    #[test]
    fn force_boot_disarmed_clears_armed_flag() {
        let runtime = RuntimeState::new();
        runtime.set_armed(true);
        force_boot_disarmed(&runtime);
        assert!(!runtime.snapshot().armed);
    }

    #[test]
    fn apply_operator_defaults_sets_size_and_gas() {
        let runtime = RuntimeState::new();
        apply_operator_defaults(
            &runtime,
            crate::store::OperatorDefaults {
                size_eth: 0.007,
                gas_gwei: 0.25,
            },
        );
        let snap = runtime.snapshot();
        assert!((snap.size_eth - 0.007).abs() < 1e-12);
        assert!((snap.gas_gwei - 0.25).abs() < 1e-12);
    }

    #[test]
    fn missing_keys_disable_buys_without_panic() {
        let cfg = test_rpc_cfg();
        assert!(!keys_present(&cfg));
        assert!(cfg.hot_wallet_keys.is_empty());
    }

    #[tokio::test]
    async fn maybe_wallet_pool_returns_none_when_keys_missing() {
        let cfg = test_rpc_cfg();
        assert!(maybe_wallet_pool(&cfg).await.is_none());
    }

    #[test]
    fn main_wires_rebalance_ticker() {
        let src = include_str!("main.rs");
        assert!(src.contains("try_rebalance_live"));
        assert!(src.contains("Duration::from_secs(2)"));
        assert!(src.contains("rebalance_gate"));
        assert!(src.contains("force_boot_disarmed"));
        assert!(src.contains("apply_operator_defaults"));
        assert!(src.contains("load_operator_defaults"));
        assert!(
            !src.contains("set_armed(true)"),
            "boot must stay disarmed"
        );
    }

    #[test]
    fn wallet_pool_init_failure_logs_error_message() {
        let prod = include_str!("boot.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("boot production");
        assert!(prod.contains("error = %error"));
        assert!(prod.contains("wallet pool unavailable"));
        assert!(!prod.contains("rpc_url"));
        assert!(!prod.contains("%url"));
    }
}
