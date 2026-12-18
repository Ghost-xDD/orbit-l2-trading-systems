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
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

static CHEAP_FALLBACK_WARNED: AtomicBool = AtomicBool::new(false);

/// A ready-to-send hot wallet: signer address plus read/send RPC URLs.
#[derive(Clone)]
pub struct HotWallet {
    pub address: Address,
    rpc_url: String,
    exec_rpc_url: String,
    send_rpc_url: String,
    signer: PrivateKeySigner,
}

impl HotWallet {
    /// Load from an RPC URL and hex private key. Errors if the key is invalid.
    /// Send URL matches the read URL; live wallets should use [`Self::from_key_with_send`].
    pub fn from_key(rpc: &str, key: &str) -> Result<Self> {
        Self::from_key_with_send(rpc, rpc, key)
    }

    /// Reads on `rpc`, broadcasts on `send_rpc`. Empty `send_rpc` uses `rpc`.
    pub fn from_key_with_send(rpc: &str, send_rpc: &str, key: &str) -> Result<Self> {
        Self::from_key_with_urls(rpc, rpc, send_rpc, key)
    }

    /// Cheap reads on `cheap`, exec RPC on `exec`, sequencer/fallback on `send`.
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

    /// Cheap HTTP provider on the public/read RPC (`User-Agent: Mozilla/5.0`).
    pub fn provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        cheap_http(&self.rpc_url)
    }

    /// Wallet-filled provider on the exec RPC (nonce/balance/receipts).
    pub fn exec_provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        self.provider_on(&self.exec_rpc_url)
    }

    /// Wallet-filled provider on the sequencer (or send RPC) for raw broadcast.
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
    pending_opens: AtomicUsize,
    balance_wei: Mutex<Option<U256>>,
}

/// Native ETH kept on a pool wallet after a buy or sweep so the next send
/// can still pay gas. 0.001 ETH covers one 800k-gas swap at 1 gwei (0.0008)
/// plus unwrap dust. Not the dashboard buy size.
pub const GAS_FLOOR_WEI: u128 = 1_000_000_000_000_000;
pub const MAX_OPEN_PER_WALLET: usize = 3;

pub type WalletGuard = Arc<WalletSlot>;

pub struct PickedLane {
    pub slot: WalletGuard,
    pub send_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    pub pending_open: PendingOpenGuard,
}

pub struct PendingOpenGuard {
    slot: WalletGuard,
}

impl Drop for PendingOpenGuard {
    fn drop(&mut self) {
        self.slot.pending_opens.fetch_sub(1, Ordering::Relaxed);
    }
}

impl PickedLane {
    #[cfg(test)]
    fn release_send_guard(&mut self) {
        self.send_guard.take();
    }
}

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
        let mut slots = Vec::with_capacity(cfg.hot_wallet_keys.len());
        let mut addresses = HashSet::new();
        for (index, key) in cfg.hot_wallet_keys.iter().enumerate() {
            let wallet = HotWallet::from_key_with_urls(cheap, exec, send, key)
                .with_context(|| format!("load hot wallet {}", index + 1))?;
            if !addresses.insert(wallet.address) {
                bail!("duplicate_key_rejected: wallet address loaded twice");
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
                pending_opens: AtomicUsize::new(0),
                balance_wei: Mutex::new(None),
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

    pub fn pick_ready(
        &self,
        min_wei: U256,
        open_by_wallet: &HashMap<Address, usize>,
    ) -> Option<PickedLane> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        let start = self.cursor.fetch_add(1, Ordering::Relaxed) % len;
        (0..len).find_map(|offset| {
            let slot = &self.slots[(start + offset) % len];
            let open = open_by_wallet
                .get(&slot.wallet.address)
                .copied()
                .unwrap_or(0);
            let pending = slot.pending_opens.load(Ordering::Relaxed);
            if open.saturating_add(pending) >= MAX_OPEN_PER_WALLET {
                return None;
            }
            let balance = *slot
                .balance_wei
                .lock()
                .expect("wallet balance lock poisoned");
            if !(slot.enabled.load(Ordering::Relaxed)
                && slot.nonce.stuck().is_none()
                && balance.is_some_and(|value| value >= min_wei))
            {
                return None;
            }
            let send_guard = slot.send_lock.try_lock_owned()?;
            slot.pending_opens.fetch_add(1, Ordering::Relaxed);
            Some(PickedLane {
                slot: Arc::clone(slot),
                send_guard: Some(send_guard),
                pending_open: PendingOpenGuard {
                    slot: Arc::clone(slot),
                },
            })
        })
    }

    pub async fn refresh_balances(&self) {
        for slot in &self.slots {
            let fetched = match slot.wallet.provider() {
                Ok(provider) => {
                    tracing::debug!(role = "cheap", method = "eth_getBalance", "rpc");
                    provider.get_balance(slot.wallet.address).await.ok()
                }
                Err(_) => None,
            };
            let mut cache = slot
                .balance_wei
                .lock()
                .expect("wallet balance lock poisoned");
            if let Some(balance) = fetched {
                *cache = Some(balance);
            }
        }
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

    pub fn first(&self) -> Option<WalletGuard> {
        self.slots.first().cloned()
    }

    pub fn slot_for_position_wallet(&self, address: Option<Address>) -> Option<WalletGuard> {
        match address {
            None => self.first(),
            Some(address) => self
                .slots
                .iter()
                .find(|slot| slot.wallet.address == address)
                .cloned(),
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
        let fetched = match slot.wallet.provider() {
            Ok(provider) => {
                tracing::debug!(role = "cheap", method = "eth_getBalance", "rpc");
                provider.get_balance(slot.wallet.address).await.ok()
            }
            Err(_) => None,
        };
        let mut cache = slot
            .balance_wei
            .lock()
            .expect("wallet balance lock poisoned");
        if let Some(balance) = fetched {
            *cache = Some(balance);
        }
    }

    pub(crate) fn apply_cached_native_transfer(&self, from: Address, to: Address, amount: U256) {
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

    #[cfg(test)]
    pub(crate) fn set_test_balance(&self, index: usize, wei: U256) {
        *self.slots[index]
            .balance_wei
            .lock()
            .expect("wallet balance lock poisoned") = Some(wei);
    }

    #[cfg(test)]
    #[cfg(test)]
    pub(crate) fn from_test_slots(count: usize) -> Self {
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
                    pending_opens: AtomicUsize::new(0),
                    balance_wei: Mutex::new(Some(U256::MAX)),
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

fn rpc_url(cfg: &Config) -> Result<&str> {
    if !cfg.alchemy_rpc.trim().is_empty() {
        Ok(cfg.alchemy_rpc.trim())
    } else if !cfg.public_rpc.trim().is_empty() {
        Ok(cfg.public_rpc.trim())
    } else {
        bail!("live mode requires ALCHEMY_RPC or PUBLIC_RPC")
    }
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
    } else if !cfg.public_rpc.trim().is_empty() {
        Ok(cfg.public_rpc.trim())
    } else {
        bail!("live mode requires ALCHEMY_EXEC, ALCHEMY_RPC, or PUBLIC_RPC")
    }
}

pub fn trace_rpc_url(cfg: &Config) -> Option<&str> {
    let alchemy = cfg.alchemy_rpc.trim();
    if alchemy.is_empty() {
        None
    } else {
        Some(alchemy)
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

/// Alchemy already has the tx. Resending on the sequencer would duplicate the nonce.
/// Connection/method errors should fall back to sequencer.
pub fn should_fallback_send(err: &str) -> bool {
    let err = err.to_ascii_lowercase();
    !(err.contains("already known") || err.contains("nonce too low"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::U256;

    const KEYS: [&str; 3] = [
        "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80",
        "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d",
        "0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a",
    ];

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
    fn labels_lock_hot_wallet_copy() {
        assert_eq!(hot_wallet_label(0, 1), "Hot wallet (V3)");
        assert_eq!(hot_wallet_label(1, 2), "Hot wallet 2");
    }

    #[test]
    fn from_key_rejects_empty_key() {
        assert!(HotWallet::from_key("http://localhost:8545", "").is_err());
    }

    #[test]
    fn from_key_parses_valid_key() {
        let key = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
        let wallet = HotWallet::from_key("http://localhost:8545", key).unwrap();
        assert_ne!(wallet.address, Address::ZERO);
        assert_eq!(wallet.rpc_url(), "http://localhost:8545");
        assert_eq!(wallet.send_rpc_url(), "http://localhost:8545");
    }

    #[test]
    fn from_key_with_send_keeps_reads_off_sequencer() {
        let key = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
        let wallet = HotWallet::from_key_with_send(
            "https://alchemy.example/rpc",
            "https://sequencer.mainnet.chain.robinhood.com",
            key,
        )
        .unwrap();
        assert_eq!(wallet.rpc_url(), "https://alchemy.example/rpc");
        assert_eq!(
            wallet.send_rpc_url(),
            "https://sequencer.mainnet.chain.robinhood.com"
        );
    }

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
        assert!(
            !prod.contains(".user_agent(\"Mozilla/5.0 \""),
            "do not pad or variant the cheap User-Agent"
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
    fn cheap_rpc_url_falls_back_to_exec() {
        let mut cfg = test_rpc_cfg();
        cfg.public_rpc.clear();
        cfg.alchemy_exec = "https://exec.example/rpc".into();
        assert_eq!(cheap_rpc_url(&cfg).unwrap(), "https://exec.example/rpc");
    }

    #[test]
    fn exec_rpc_url_prefers_exec_then_legacy_alchemy() {
        let mut cfg = test_rpc_cfg();
        cfg.alchemy_exec = "https://exec.example/rpc".into();
        cfg.alchemy_rpc = "https://trace.example/rpc".into();
        assert_eq!(exec_rpc_url(&cfg).unwrap(), "https://exec.example/rpc");
        cfg.alchemy_exec.clear();
        assert_eq!(exec_rpc_url(&cfg).unwrap(), "https://trace.example/rpc");
    }

    #[test]
    fn trace_rpc_url_is_legacy_alchemy() {
        let mut cfg = test_rpc_cfg();
        cfg.alchemy_rpc = "https://trace.example/rpc".into();
        assert_eq!(trace_rpc_url(&cfg).unwrap(), "https://trace.example/rpc");
        cfg.alchemy_rpc.clear();
        assert!(trace_rpc_url(&cfg).is_none());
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
    fn broadcast_uses_exec_url_not_cheap() {
        let urls = broadcast_rpc_urls(
            "https://exec.example/rpc",
            "https://sequencer.mainnet.chain.robinhood.com",
        );
        assert_eq!(urls[0], "https://exec.example/rpc");
        assert_ne!(urls[0], "https://public.example/rpc");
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
    fn broadcast_rpc_urls_alchemy_then_sequencer_fallback() {
        assert_eq!(
            broadcast_rpc_urls(
                "https://alchemy.example/rpc",
                "https://sequencer.mainnet.chain.robinhood.com"
            ),
            vec![
                "https://alchemy.example/rpc",
                "https://sequencer.mainnet.chain.robinhood.com"
            ]
        );
        assert_eq!(
            broadcast_rpc_urls("https://alchemy.example/rpc", ""),
            vec!["https://alchemy.example/rpc"]
        );
        assert_eq!(
            broadcast_rpc_urls("https://alchemy.example/rpc", "https://alchemy.example/rpc"),
            vec!["https://alchemy.example/rpc"]
        );
    }

    #[test]
    fn sequencer_accept_errors_do_not_fallback_resend() {
        assert!(!should_fallback_send("already known"));
        assert!(!should_fallback_send("nonce too low"));
        assert!(should_fallback_send("method does not exist"));
        assert!(should_fallback_send("connection refused"));
        assert!(should_fallback_send("429 too many requests"));
    }

    fn test_rpc_cfg() -> Config {
        Config {
            database_url: "sqlite://unused.db".to_owned(),
            sequencer_feed_ws: String::new(),
            alchemy_ws: String::new(),
            alchemy_rpc: String::new(),
            alchemy_exec: String::new(),
            public_rpc: String::new(),
            sequencer_rpc: String::new(),
            hot_wallet_key: String::new(),
            hot_wallet_keys: Vec::new(),
            router: Address::ZERO,
            weth: Address::ZERO,
            v3_factory: Address::ZERO,
            server_bind: "127.0.0.1:0".to_owned(),
            admin_token: String::new(),
        }
    }

    #[test]
    fn keys_csv_parses_two() {
        let keys = parse_keys("0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80,0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d").unwrap();
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn duplicate_key_rejected() {
        let k = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
        assert!(parse_keys(&format!("{k},{k}")).is_err());
    }

    #[test]
    fn pick_ready_skips_stuck() {
        let pool = WalletPool::from_test_slots(2);
        pool.slots[0].nonce.mark_stuck(7, None, false);
        let g = pool.pick_ready(U256::ZERO, &HashMap::new()).unwrap();
        assert_eq!(g.slot.wallet.address, pool.slots[1].wallet.address);
    }

    #[test]
    fn two_picks_cannot_share_a_lane_while_guard_held() {
        let pool = WalletPool::from_test_slots(1);
        let first = pool
            .pick_ready(U256::ZERO, &HashMap::new())
            .expect("first pick");
        assert!(
            pool.pick_ready(U256::ZERO, &HashMap::new()).is_none(),
            "same lane must skip while send mutex is held"
        );
        drop(first);
        assert!(pool.pick_ready(U256::ZERO, &HashMap::new()).is_some());
    }

    #[test]
    fn concurrent_picks_take_different_lanes() {
        let pool = WalletPool::from_test_slots(2);
        let a = pool.pick_ready(U256::ZERO, &HashMap::new()).unwrap();
        let b = pool.pick_ready(U256::ZERO, &HashMap::new()).unwrap();
        assert_ne!(a.slot.wallet.address, b.slot.wallet.address);
        assert!(pool.pick_ready(U256::ZERO, &HashMap::new()).is_none());
    }

    #[test]
    fn pick_skips_wallet_at_open_cap_and_uses_the_other() {
        let pool = WalletPool::from_test_slots(2);
        let mut open = HashMap::new();
        open.insert(pool.slots[0].wallet.address, 3);
        let picked = pool.pick_ready(U256::ZERO, &open).unwrap();
        assert_eq!(picked.slot.wallet.address, pool.slots[1].wallet.address);
    }

    #[test]
    fn pending_open_counts_toward_cap_after_send_guard_releases() {
        let pool = WalletPool::from_test_slots(1);
        let mut open = HashMap::new();
        open.insert(pool.slots[0].wallet.address, 2);

        let mut first = pool.pick_ready(U256::ZERO, &open).expect("first pick");
        first.release_send_guard();

        assert!(
            pool.pick_ready(U256::ZERO, &open).is_none(),
            "pending open should keep the wallet at cap until handle_copy finishes"
        );

        drop(first);
        assert!(pool.pick_ready(U256::ZERO, &open).is_some());
    }

    #[test]
    fn pick_requires_gas_floor_on_top_of_size() {
        let pool = WalletPool::from_test_slots(1);
        let need = U256::from(10_000_000_000_000_000u128); // 0.01
        pool.set_test_balance(0, need + U256::from(GAS_FLOOR_WEI) - U256::from(1u64));
        assert!(pool.pick_ready(need + U256::from(GAS_FLOOR_WEI), &HashMap::new()).is_none());
        pool.set_test_balance(0, need + U256::from(GAS_FLOOR_WEI));
        assert!(pool.pick_ready(need + U256::from(GAS_FLOOR_WEI), &HashMap::new()).is_some());
    }

    #[test]
    fn legacy_null_wallet_falls_back_to_first_slot() {
        let pool = WalletPool::from_test_slots(2);
        let recovered = pool.slot_for_position_wallet(None).unwrap();
        assert!(Arc::ptr_eq(&recovered, &pool.slots[0]));
    }

    #[test]
    fn unknown_wallet_address_does_not_fallback_to_first() {
        let pool = WalletPool::from_test_slots(2);
        let unknown = Address::from([0xde; 20]);
        assert!(pool.slot_for_position_wallet(Some(unknown)).is_none());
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

    #[tokio::test]
    async fn refresh_does_not_blank_cached_balance_on_rpc_error() {
        let pool = WalletPool::from_test_slots(1);
        pool.set_test_balance(0, U256::from(1u64));
        pool.refresh_balances().await;
        assert_eq!(
            pool.balance_wei(pool.slots[0].wallet.address),
            Some(U256::from(1u64))
        );
    }
}
