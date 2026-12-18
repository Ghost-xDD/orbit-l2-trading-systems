//! Hot-wallet signer + HTTP provider. NEVER logs the private key.

use crate::config::Config;
use crate::exec::ExecSendLock;
use crate::nonce::NonceManager;
use alloy::network::EthereumWallet;
use alloy::primitives::{Address, U256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::signers::local::PrivateKeySigner;
use alloy::transports::http::{reqwest::Client, Http};
use anyhow::{bail, Context, Result};
use std::collections::{HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

static CHEAP_FALLBACK_WARNED: AtomicBool = AtomicBool::new(false);

const WEI_PER_ETH: f64 = 1e18;

pub const GAS_FLOOR_WEI: u128 = 1_000_000_000_000_000;

fn wei_to_eth(wei: U256) -> f64 {
    wei.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETH
}

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WalletCard {
    pub address: Address,
    pub enabled: bool,
    pub eth: f64,
    pub nonce: Option<u64>,
    pub in_flight: bool,
    pub label: String,
    pub seeded: bool,
    pub swapper: Address,
    pub swapper_eth: Option<f64>,
    pub swapper_label: Option<String>,
}

#[derive(Clone)]
pub struct HotWallet {
    pub address: Address,
    rpc_url: String,
    exec_rpc_url: String,
    send_rpc_url: String,
    signer: PrivateKeySigner,
}

impl HotWallet {
    pub fn from_key(rpc: &str, key: &str) -> Result<Self> {
        Self::from_key_with_send(rpc, rpc, key)
    }

    pub fn from_key_with_send(rpc: &str, send_rpc: &str, key: &str) -> Result<Self> {
        Self::from_key_with_urls(rpc, rpc, send_rpc, key)
    }

    pub fn from_key_with_urls(cheap: &str, exec: &str, send: &str, key: &str) -> Result<Self> {
        if key.trim().is_empty() {
            anyhow::bail!("hot wallet key is empty");
        }
        let signer: PrivateKeySigner = key
            .trim()
            .parse()
            .context("hot wallet key is not a valid private key")?;
        let rpc_url = cheap.trim().to_owned();
        let exec_rpc_url = exec.trim().to_owned();
        let send = send.trim();
        Ok(Self {
            address: signer.address(),
            send_rpc_url: if send.is_empty() {
                rpc_url.clone()
            } else {
                send.to_owned()
            },
            rpc_url,
            exec_rpc_url,
            signer,
        })
    }

    pub fn rpc_url(&self) -> &str {
        &self.rpc_url
    }

    pub fn exec_rpc_url(&self) -> &str {
        &self.exec_rpc_url
    }

    pub fn send_rpc_url(&self) -> &str {
        &self.send_rpc_url
    }

    pub fn provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        cheap_http(&self.rpc_url)
    }

    pub fn exec_provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        self.provider_on(&self.exec_rpc_url)
    }

    pub fn send_provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        self.provider_on(&self.send_rpc_url)
    }

    fn provider_on(&self, url: &str) -> Result<impl Provider<Http<Client>> + Clone> {
        let wallet = EthereumWallet::from(self.signer.clone());
        Ok(ProviderBuilder::new()
            .with_recommended_fillers()
            .wallet(wallet)
            .on_http(url.parse().context("invalid RPC URL")?))
    }

    pub fn ethereum_wallet(&self) -> EthereumWallet {
        EthereumWallet::from(self.signer.clone())
    }
}

pub fn cheap_http(url: &str) -> Result<impl Provider<Http<Client>> + Clone> {
    let client = Client::builder()
        .user_agent("Mozilla/5.0")
        .build()
        .context("cheap http client")?;
    let http = Http::with_client(client, url.parse().context("invalid cheap RPC URL")?);
    let is_local = http.guess_local();
    let rpc = alloy::rpc::client::ClientBuilder::default().transport(http, is_local);
    Ok(ProviderBuilder::new().on_client(rpc))
}

pub struct WalletSlot {
    pub wallet: HotWallet,
    pub nonce: Arc<NonceManager>,
    pub send_lock: ExecSendLock,
    pub enabled: AtomicBool,
    pub label: String,
    balance_wei: Mutex<Option<U256>>,
    pub swapper: Address,
    swapper_wei: Mutex<Option<U256>>,
}

impl WalletSlot {
    pub fn cached_swapper_wei(&self) -> Option<U256> {
        *self.swapper_wei.lock().expect("swapper balance lock poisoned")
    }

    pub fn apply_cached_swapper_spend(&self, amount: U256) {
        let mut cache = self.swapper_wei.lock().expect("swapper balance lock poisoned");
        if let Some(float) = *cache {
            *cache = Some(float.saturating_sub(amount));
        }
    }
}

pub type WalletGuard = Arc<WalletSlot>;

pub fn align_swappers(key_count: usize, swapper_count: usize) -> Result<()> {
    if key_count != swapper_count {
        bail!(
            "SWAPPER_V4S length ({swapper_count}) must match HOT_WALLET_KEYS length ({key_count})"
        );
    }
    Ok(())
}

pub struct PickedLane {
    pub slot: WalletGuard,
    pub send_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl PickedLane {}

pub struct WalletPool {
    pub slots: Vec<WalletGuard>,
    cursor: AtomicUsize,
}

impl WalletPool {
    pub async fn from_env(cfg: &Config) -> Result<Arc<Self>> {
        let cheap = cheap_rpc_url(cfg)?;
        let exec = exec_rpc_url(cfg)?;
        if cheap == exec && !CHEAP_FALLBACK_WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!(role = "cheap", "cheap RPC falling back to exec");
        }
        let send = cfg.sequencer_rpc.trim();
        align_swappers(cfg.hot_wallet_keys.len(), cfg.swapper_v4s.len())?;
        let mut slots = Vec::with_capacity(cfg.hot_wallet_keys.len());
        let mut addresses = HashSet::new();
        let mut swappers = HashSet::new();
        for (index, (key, swapper)) in cfg
            .hot_wallet_keys
            .iter()
            .zip(cfg.swapper_v4s.iter().copied())
            .enumerate()
        {
            let wallet = HotWallet::from_key_with_urls(cheap, exec, send, key)
                .with_context(|| format!("load hot wallet {}", index + 1))?;
            if !addresses.insert(wallet.address) {
                bail!("duplicate_key_rejected: wallet address loaded twice");
            }
            if swapper.is_zero() {
                bail!("SWAPPER_V4 is unset");
            }
            if !swappers.insert(swapper) {
                bail!("swapper address loaded twice; each key requires its own swapper");
            }
            let nonce = Arc::new(
                NonceManager::seed(&wallet)
                    .await
                    .with_context(|| format!("seed nonce for wallet {}", index + 1))?,
            );
            slots.push(Arc::new(WalletSlot {
                wallet,
                nonce,
                send_lock: ExecSendLock::new(),
                enabled: AtomicBool::new(true),
                label: hot_wallet_label(index, cfg.hot_wallet_keys.len()),
                balance_wei: Mutex::new(None),
                swapper,
                swapper_wei: Mutex::new(None),
            }));
        }
        if slots.is_empty() {
            bail!("live mode requires HOT_WALLET_KEY or HOT_WALLET_KEYS");
        }
        Ok(Arc::new(Self {
            slots,
            cursor: AtomicUsize::new(0),
        }))
    }

    pub fn pick(&self, need_wei: U256) -> Option<PickedLane> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        let start = self.cursor.fetch_add(1, Ordering::Relaxed) % len;
        (0..len).find_map(|offset| {
            let slot = &self.slots[(start + offset) % len];
            let eoa = *slot.balance_wei.lock().expect("wallet balance lock poisoned");
            let swapper_float =
                *slot.swapper_wei.lock().expect("swapper balance lock poisoned");
            if !(slot.enabled.load(Ordering::Relaxed)
                && slot.nonce.stuck().is_none()
                && swapper_float.is_some_and(|value| value >= need_wei)
                && eoa.is_some_and(|value| value >= U256::from(GAS_FLOOR_WEI)))
            {
                return None;
            }
            let send_guard = slot.send_lock.try_lock_owned()?;
            Some(PickedLane {
                slot: Arc::clone(slot),
                send_guard: Some(send_guard),
            })
        })
    }

    pub async fn refresh_balances(&self) {
        for slot in &self.slots {
            let (hot, swapper) = match slot.wallet.provider() {
                Ok(provider) => {
                    tracing::debug!(role = "cheap", method = "eth_getBalance", "rpc");
                    (
                        provider.get_balance(slot.wallet.address).await.ok(),
                        if slot.swapper.is_zero() {
                            None
                        } else {
                            provider.get_balance(slot.swapper).await.ok()
                        },
                    )
                }
                Err(_) => (None, None),
            };
            if let Some(balance) = hot {
                *slot.balance_wei.lock().expect("wallet balance lock poisoned") = Some(balance);
            }
            if slot.swapper.is_zero() {
                continue;
            }
            if let Some(balance) = swapper {
                *slot.swapper_wei.lock().expect("swapper balance lock poisoned") = Some(balance);
            }
        }
    }

    pub async fn refresh_slot(&self, address: Address) {
        let Some(slot) = self
            .slots
            .iter()
            .find(|slot| slot.wallet.address == address)
        else {
            return;
        };
        let (hot, swapper) = match slot.wallet.provider() {
            Ok(provider) => {
                tracing::debug!(role = "cheap", method = "eth_getBalance", "rpc");
                (
                    provider.get_balance(slot.wallet.address).await.ok(),
                    if slot.swapper.is_zero() {
                        None
                    } else {
                        provider.get_balance(slot.swapper).await.ok()
                    },
                )
            }
            Err(_) => (None, None),
        };
        if let Some(balance) = hot {
            *slot.balance_wei.lock().expect("wallet balance lock poisoned") = Some(balance);
        }
        if slot.swapper.is_zero() {
            return;
        }
        if let Some(balance) = swapper {
            *slot.swapper_wei.lock().expect("swapper balance lock poisoned") = Some(balance);
        }
    }

    pub fn apply_cached_native_transfer(&self, from: Address, to: Address, amount: U256) {
        let adjust = |address: Address, subtract: bool| {
            let Some(slot) = self
                .slots
                .iter()
                .find(|slot| slot.wallet.address == address)
            else {
                return;
            };
            let mut cache = slot
                .balance_wei
                .lock()
                .expect("wallet balance lock poisoned");
            if let Some(balance) = *cache {
                *cache = Some(if subtract {
                    balance.saturating_sub(amount)
                } else {
                    balance.saturating_add(amount)
                });
            }
        };
        adjust(from, true);
        adjust(to, false);
    }

    pub fn balance_wei(&self, address: Address) -> Option<U256> {
        self.slots
            .iter()
            .find(|slot| slot.wallet.address == address)
            .and_then(|slot| {
                *slot
                    .balance_wei
                    .lock()
                    .expect("wallet balance lock poisoned")
            })
    }

    pub fn set_enabled(&self, address: Address, enabled: bool) -> bool {
        let Some(slot) = self
            .slots
            .iter()
            .find(|slot| slot.wallet.address == address)
        else {
            return false;
        };
        slot.enabled.store(enabled, Ordering::Relaxed);
        true
    }

    pub fn cards(&self) -> Vec<WalletCard> {
        let count = self.slots.len();
        self.slots
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                let wei = *slot.balance_wei.lock().expect("wallet balance lock poisoned");
                let swapper_wei =
                    *slot.swapper_wei.lock().expect("swapper balance lock poisoned");
                WalletCard {
                    address: slot.wallet.address,
                    enabled: slot.enabled.load(Ordering::Relaxed),
                    eth: wei.map(wei_to_eth).unwrap_or(0.0),
                    nonce: Some(slot.nonce.peek_next()),
                    in_flight: slot.send_lock.is_locked() || slot.nonce.stuck().is_some(),
                    label: slot.label.clone(),
                    seeded: false,
                    swapper: slot.swapper,
                    swapper_eth: swapper_wei.map(wei_to_eth),
                    swapper_label: Some(swapper_label(index, count)),
                }
            })
            .collect()
    }

    pub fn slot_by_address(&self, address: Address) -> Option<WalletGuard> {
        self.slots
            .iter()
            .find(|slot| slot.wallet.address == address)
            .cloned()
    }

    #[cfg(test)]
    pub(crate) fn set_test_balance(&self, index: usize, wei: U256) {
        *self.slots[index]
            .balance_wei
            .lock()
            .expect("wallet balance lock poisoned") = Some(wei);
    }

    #[cfg(test)]
    pub(crate) fn set_test_swapper_wei(&self, index: usize, wei: Option<U256>) {
        *self.slots[index]
            .swapper_wei
            .lock()
            .expect("swapper balance lock poisoned") = wei;
    }

    #[cfg(test)]
    pub(crate) fn from_test_slot(swapper: Address) -> Self {
        Self::from_test_slots_with_swapper(1, |_| swapper)
    }

    #[cfg(test)]
    pub(crate) fn from_test_slots(count: usize) -> Self {
        Self::from_test_slots_with_swapper(count, |index| Address::from([(index + 1) as u8; 20]))
    }

    #[cfg(test)]
    fn from_test_slots_with_swapper(
        count: usize,
        swapper_for: impl Fn(usize) -> Address,
    ) -> Self {
        const KEYS: [&str; 3] = [
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80",
            "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d",
            "0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a",
        ];
        let slots = (0..count)
            .map(|index| {
                Arc::new(WalletSlot {
                    wallet: HotWallet::from_key("http://localhost:8545", KEYS[index]).unwrap(),
                    nonce: Arc::new(NonceManager::seed_at(0)),
                    send_lock: ExecSendLock::new(),
                    enabled: AtomicBool::new(true),
                    label: hot_wallet_label(index, count),
                    balance_wei: Mutex::new(Some(U256::MAX)),
                    swapper: swapper_for(index),
                    swapper_wei: Mutex::new(Some(U256::MAX)),
                })
            })
            .collect();
        Self {
            slots,
            cursor: AtomicUsize::new(0),
        }
    }
}

pub fn hot_wallet_label(index: usize, count: usize) -> String {
    if count <= 1 || index == 0 {
        "Hot wallet (V3)".to_owned()
    } else {
        format!("Hot wallet {}", index + 1)
    }
}

pub fn swapper_label(index: usize, count: usize) -> String {
    if count <= 1 || index == 0 {
        "Grad swapper".to_owned()
    } else {
        format!("Grad swapper {}", index + 1)
    }
}

pub fn parse_keys(csv: &str) -> Result<Vec<String>> {
    let keys: Vec<_> = csv
        .split(',')
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if keys.is_empty() {
        bail!("wallet key list is empty");
    }
    let mut unique = HashSet::new();
    for key in &keys {
        if !unique.insert(key.to_ascii_lowercase()) {
            bail!("duplicate_key_rejected");
        }
    }
    Ok(keys)
}

pub fn cheap_rpc_url(cfg: &Config) -> Result<&str> {
    if !cfg.public_rpc.trim().is_empty() {
        Ok(cfg.public_rpc.trim())
    } else {
        exec_rpc_url(cfg)
    }
}

pub fn exec_rpc_url(cfg: &Config) -> Result<&str> {
    if !cfg.alchemy_exec.trim().is_empty() {
        Ok(cfg.alchemy_exec.trim())
    } else if !cfg.alchemy_rpc.trim().is_empty() {
        Ok(cfg.alchemy_rpc.trim())
    } else {
        bail!("live mode requires ALCHEMY_EXEC or ALCHEMY_RPC")
    }
}

/// Fire-path slot0 / getLaunchedToken / simulate / send. Never ALCHEMY_RPC.
pub fn fire_exec_rpc_url(cfg: &Config) -> Result<&str> {
    if !cfg.alchemy_exec.trim().is_empty() {
        Ok(cfg.alchemy_exec.trim())
    } else {
        bail!("fire path requires ALCHEMY_EXEC")
    }
}

pub fn pick_send_rpc<'a>(_cfg: &'a Config, exec: &'a str) -> &'a str {
    exec
}

pub fn broadcast_rpc_urls<'a>(read: &'a str, sequencer: &'a str) -> Vec<&'a str> {
    let sequencer = sequencer.trim();
    let read = read.trim();
    if sequencer.is_empty() || sequencer == read {
        vec![read]
    } else {
        vec![read, sequencer]
    }
}

pub fn should_fallback_send(err: &str) -> bool {
    let err = err.to_ascii_lowercase();
    !(err.contains("already known") || err.contains("nonce too low"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_rpc_cfg;

    const KEYS: [&str; 3] = [
        "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80",
        "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d",
        "0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a",
    ];

    #[test]
    fn cheap_http_is_exported_with_mozilla_ua() {
        let prod = include_str!("wallet.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("wallet.rs production source");
        assert!(
            prod.contains("pub fn cheap_http"),
            "cheap_http must be exported for dest/fallback cheap clients"
        );
        assert!(
            prod.contains(".user_agent(\"Mozilla/5.0\")"),
            "cheap HTTP User-Agent must stay exactly Mozilla/5.0"
        );
    }

    #[test]
    fn cheap_rpc_url_prefers_public() {
        let mut cfg = test_rpc_cfg();
        cfg.public_rpc = "https://public.example/rpc".into();
        cfg.alchemy_rpc = "https://trace.example/rpc".into();
        cfg.alchemy_exec = "https://exec.example/rpc".into();
        assert_eq!(cheap_rpc_url(&cfg).unwrap(), "https://public.example/rpc");
    }

    #[test]
    fn cheap_rpc_url_falls_back_to_exec_when_public_empty() {
        let mut cfg = test_rpc_cfg();
        cfg.public_rpc.clear();
        cfg.alchemy_exec = "https://exec.example/rpc".into();
        assert_eq!(cheap_rpc_url(&cfg).unwrap(), "https://exec.example/rpc");
    }

    #[test]
    fn exec_rpc_url_prefers_alchemy_exec_then_second_key_then_alchemy_rpc() {
        let mut cfg = test_rpc_cfg();
        cfg.alchemy_exec = "https://exec.example/rpc".into();
        cfg.alchemy_rpc = "https://alchemy.example/rpc".into();
        assert_eq!(exec_rpc_url(&cfg).unwrap(), "https://exec.example/rpc");

        cfg.alchemy_exec.clear();
        assert_eq!(exec_rpc_url(&cfg).unwrap(), "https://alchemy.example/rpc");
    }

    #[test]
    fn exec_rpc_url_reads_second_alchemy_key_via_config() {
        let mut cfg = test_rpc_cfg();
        cfg.alchemy_exec = "https://second-key.example/rpc".into();
        assert_eq!(exec_rpc_url(&cfg).unwrap(), "https://second-key.example/rpc");
    }

    #[test]
    fn pick_send_rpc_is_exec_not_sequencer() {
        let mut cfg = test_rpc_cfg();
        cfg.alchemy_exec = "https://exec.example/rpc".into();
        cfg.sequencer_rpc = "https://sequencer.mainnet.chain.robinhood.com".into();
        let exec = exec_rpc_url(&cfg).unwrap();
        assert_eq!(pick_send_rpc(&cfg, exec), exec);
    }

    #[test]
    fn fire_exec_rpc_url_never_falls_back_to_alchemy_rpc() {
        let mut cfg = test_rpc_cfg();
        cfg.alchemy_rpc = "https://trace.example/rpc".into();
        cfg.alchemy_exec.clear();
        assert!(fire_exec_rpc_url(&cfg).is_err());
        cfg.alchemy_exec = "https://exec.example/rpc".into();
        assert_eq!(fire_exec_rpc_url(&cfg).unwrap(), "https://exec.example/rpc");
    }

    #[test]
    fn broadcast_rpc_urls_exec_then_sequencer() {
        assert_eq!(
            broadcast_rpc_urls(
                "https://exec.example/rpc",
                "https://sequencer.mainnet.chain.robinhood.com"
            ),
            vec![
                "https://exec.example/rpc",
                "https://sequencer.mainnet.chain.robinhood.com"
            ]
        );
    }

    #[test]
    fn should_fallback_send_exec_first_policy() {
        assert!(!should_fallback_send("already known"));
        assert!(!should_fallback_send("nonce too low"));
        assert!(should_fallback_send("connection refused"));
    }

    #[test]
    fn pick_skips_nonce_stuck_lane() {
        let pool = WalletPool::from_test_slots(2);
        pool.slots[0].nonce.mark_stuck(7, None, false);
        let picked = pool.pick(U256::ZERO).unwrap();
        assert_eq!(picked.slot.wallet.address, pool.slots[1].wallet.address);
    }

    #[test]
    fn two_picks_cannot_share_a_lane_while_guard_held() {
        let pool = WalletPool::from_test_slots(1);
        let first = pool.pick(U256::ZERO).expect("first pick");
        assert!(
            pool.pick(U256::ZERO).is_none(),
            "same lane must skip while send mutex is held"
        );
        drop(first);
        assert!(pool.pick(U256::ZERO).is_some());
    }

    #[test]
    fn concurrent_picks_take_different_lanes() {
        let pool = WalletPool::from_test_slots(2);
        let a = pool.pick(U256::ZERO).unwrap();
        let b = pool.pick(U256::ZERO).unwrap();
        assert_ne!(a.slot.wallet.address, b.slot.wallet.address);
        assert!(pool.pick(U256::ZERO).is_none());
    }

    #[test]
    fn empty_pool_pick_returns_none_without_waiting() {
        let pool = WalletPool {
            slots: Vec::new(),
            cursor: AtomicUsize::new(0),
        };
        assert!(pool.pick(U256::ZERO).is_none());
    }

    #[test]
    fn pick_skips_low_swapper_float_even_when_eoa_is_fat() {
        let pool = WalletPool::from_test_slots(1);
        pool.set_test_balance(0, U256::from(GAS_FLOOR_WEI) * U256::from(10u64));
        pool.set_test_swapper_wei(0, Some(U256::from(100u64)));
        assert!(pool.pick(U256::from(200u64)).is_none());
        assert!(pool.pick(U256::from(100u64)).is_some());
    }

    #[test]
    fn pick_skips_eoa_below_gas_floor_even_when_swapper_is_fat() {
        let pool = WalletPool::from_test_slots(1);
        pool.set_test_swapper_wei(0, Some(U256::MAX));
        pool.set_test_balance(0, U256::from(GAS_FLOOR_WEI) - U256::from(1u64));
        assert!(pool.pick(U256::from(1u64)).is_none());
        pool.set_test_balance(0, U256::from(GAS_FLOOR_WEI));
        assert!(pool.pick(U256::from(1u64)).is_some());
    }

    #[test]
    fn pick_skips_missing_swapper_cache() {
        let pool = WalletPool::from_test_slots(1);
        pool.set_test_swapper_wei(0, None);
        assert!(pool.pick(U256::ZERO).is_none());
    }

    #[test]
    fn apply_cached_swapper_spend_debits_that_slot_only() {
        let pool = WalletPool::from_test_slots(2);
        pool.set_test_swapper_wei(0, Some(U256::from(9u64)));
        pool.set_test_swapper_wei(1, Some(U256::from(9u64)));
        pool.slots[0].apply_cached_swapper_spend(U256::from(3u64));
        assert_eq!(pool.slots[0].cached_swapper_wei(), Some(U256::from(6u64)));
        assert_eq!(pool.slots[1].cached_swapper_wei(), Some(U256::from(9u64)));
        pool.slots[0].apply_cached_swapper_spend(U256::from(9u64));
        assert_eq!(pool.slots[0].cached_swapper_wei(), Some(U256::ZERO));
    }

    #[test]
    fn refresh_balances_source_reads_slot_swapper() {
        let prod = include_str!("wallet.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("wallet production");
        assert!(prod.contains("get_balance(slot.swapper)"));
        assert!(prod.contains("get_balance(slot.wallet.address)"));
    }

    #[test]
    fn cards_include_swapper_fields() {
        let pool = WalletPool::from_test_slots(1);
        let card = &pool.cards()[0];
        assert_eq!(card.swapper, pool.slots[0].swapper);
        assert!(card.swapper_eth.is_some());
        assert_eq!(card.swapper_label.as_deref(), Some("Grad swapper"));
    }

    #[test]
    fn swapper_label_numbers_after_first() {
        assert_eq!(swapper_label(0, 1), "Grad swapper");
        assert_eq!(swapper_label(1, 2), "Grad swapper 2");
    }

    #[test]
    fn cards_report_enabled_nonce_and_float() {
        let pool = WalletPool::from_test_slots(3);
        let cards = pool.cards();
        assert_eq!(cards.len(), 3);
        assert!(cards[0].enabled);
        assert_eq!(cards[0].nonce, Some(0));
        assert!(cards[0].eth > 0.0);
        assert!(!cards[0].in_flight);
    }

    #[test]
    fn set_enabled_false_then_card_disabled() {
        let pool = WalletPool::from_test_slots(1);
        let addr = pool.slots[0].wallet.address;
        assert!(pool.set_enabled(addr, false));
        assert!(!pool.cards()[0].enabled);
    }

    #[test]
    fn unknown_address_set_enabled_false() {
        let pool = WalletPool::from_test_slots(1);
        assert!(!pool.set_enabled(Address::ZERO, false));
    }

    #[test]
    fn from_key_with_urls_keeps_cheap_and_exec_apart() {
        let wallet = HotWallet::from_key_with_urls(
            "https://public.example/rpc",
            "https://exec.example/rpc",
            "https://sequencer.mainnet.chain.robinhood.com",
            KEYS[0],
        )
        .unwrap();
        assert_eq!(wallet.rpc_url(), "https://public.example/rpc");
        assert_eq!(wallet.exec_rpc_url(), "https://exec.example/rpc");
        assert_eq!(
            wallet.send_rpc_url(),
            "https://sequencer.mainnet.chain.robinhood.com"
        );
    }

    #[test]
    fn gas_floor_is_one_millieth() {
        assert_eq!(GAS_FLOOR_WEI, 1_000_000_000_000_000);
    }

    #[test]
    fn cards_default_seeded_false() {
        let pool = WalletPool::from_test_slots(1);
        assert!(!pool.cards()[0].seeded);
    }

    #[test]
    fn apply_cached_native_transfer_updates_both_slots() {
        let pool = WalletPool::from_test_slots(2);
        pool.set_test_balance(0, U256::from(100u64));
        pool.set_test_balance(1, U256::from(10u64));
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        pool.apply_cached_native_transfer(from, to, U256::from(30u64));
        assert_eq!(pool.balance_wei(from), Some(U256::from(70u64)));
        assert_eq!(pool.balance_wei(to), Some(U256::from(40u64)));
    }

    #[test]
    fn apply_cached_native_transfer_leaves_none_slots() {
        let pool = WalletPool::from_test_slots(2);
        pool.set_test_balance(0, U256::from(100u64));
        *pool.slots[1]
            .balance_wei
            .lock()
            .expect("wallet balance lock poisoned") = None;
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        pool.apply_cached_native_transfer(from, to, U256::from(30u64));
        assert_eq!(pool.balance_wei(from), Some(U256::from(70u64)));
        assert_eq!(pool.balance_wei(to), None);
    }

    #[test]
    fn align_swappers_rejects_length_mismatch() {
        assert!(align_swappers(2, 1).is_err());
        assert!(align_swappers(1, 1).is_ok());
        assert!(align_swappers(0, 0).is_ok());
    }

    #[test]
    fn from_test_slots_give_unique_swappers() {
        let pool = WalletPool::from_test_slots(2);
        assert_ne!(pool.slots[0].swapper, pool.slots[1].swapper);
        assert!(!pool.slots[0].swapper.is_zero());
        assert!(!pool.slots[1].swapper.is_zero());
    }

    #[test]
    fn from_env_source_zips_swapper_v4s() {
        let prod = include_str!("wallet.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("wallet production");
        assert!(prod.contains("align_swappers"));
        assert!(prod.contains("swapper_v4s"));
        assert!(prod.contains("swapper address loaded twice"));
    }
}
