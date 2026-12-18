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
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A ready-to-send hot wallet: signer address plus RPC URL.
#[derive(Clone)]
pub struct HotWallet {
    pub address: Address,
    rpc_url: String,
    signer: PrivateKeySigner,
}

impl HotWallet {
    /// Load from an RPC URL and hex private key. Errors if the key is invalid.
    pub fn from_key(rpc: &str, key: &str) -> Result<Self> {
        if key.trim().is_empty() {
            anyhow::bail!("hot wallet key is empty");
        }
        let signer: PrivateKeySigner = key
            .trim()
            .parse()
            .context("hot wallet key is not a valid private key")?;
        Ok(Self {
            address: signer.address(),
            rpc_url: rpc.trim().to_owned(),
            signer,
        })
    }

    pub fn rpc_url(&self) -> &str {
        &self.rpc_url
    }

    /// Wallet-filled provider (auto nonce/gas/chain-id fillers on read path).
    pub fn provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        let wallet = EthereumWallet::from(self.signer.clone());
        Ok(ProviderBuilder::new()
            .with_recommended_fillers()
            .wallet(wallet)
            .on_http(self.rpc_url.parse().context("invalid RPC URL")?))
    }

    pub fn ethereum_wallet(&self) -> EthereumWallet {
        EthereumWallet::from(self.signer.clone())
    }
}

pub struct WalletSlot {
    pub wallet: HotWallet,
    pub nonce: Arc<NonceManager>,
    pub send_lock: ExecSendLock,
    pub swapper: Address,
    pub enabled: AtomicBool,
    pub label: String,
    balance_wei: Mutex<Option<U256>>,
    hot_balance_wei: Mutex<Option<U256>>,
}

pub type WalletGuard = Arc<WalletSlot>;

pub struct WalletPool {
    pub slots: Vec<WalletGuard>,
    cursor: AtomicUsize,
}

impl WalletPool {
    pub async fn from_env(cfg: &Config) -> Result<Arc<Self>> {
        align_swappers(cfg.hot_wallet_keys.len(), cfg.swapper_v4s.len())?;
        let rpc = rpc_url(cfg)?;
        let mut slots = Vec::with_capacity(cfg.hot_wallet_keys.len());
        let mut addresses = HashSet::new();
        let mut swappers = HashSet::new();

        for (index, (key, swapper)) in cfg
            .hot_wallet_keys
            .iter()
            .zip(cfg.swapper_v4s.iter().copied())
            .enumerate()
        {
            let wallet = HotWallet::from_key(rpc, key)
                .with_context(|| format!("load hot wallet {}", index + 1))?;
            if !addresses.insert(wallet.address) {
                bail!("duplicate_key_rejected: wallet address loaded twice");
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
                swapper,
                enabled: AtomicBool::new(true),
                label: hot_wallet_label(index, cfg.hot_wallet_keys.len()),
                balance_wei: Mutex::new(None),
                hot_balance_wei: Mutex::new(None),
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

    pub fn pick_ready(&self, min_wei: U256) -> Option<WalletGuard> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        let start = self.cursor.fetch_add(1, Ordering::Relaxed) % len;
        (0..len).find_map(|offset| {
            let slot = &self.slots[(start + offset) % len];
            let balance = *slot
                .balance_wei
                .lock()
                .expect("wallet balance lock poisoned");
            (slot.enabled.load(Ordering::Relaxed)
                && slot.nonce.stuck().is_none()
                && balance.is_some_and(|value| value >= min_wei))
            .then(|| Arc::clone(slot))
        })
    }

    pub async fn refresh_balances(&self) {
        for slot in &self.slots {
            let (hot, swapper) = match slot.wallet.provider() {
                Ok(provider) => (
                    provider.get_balance(slot.wallet.address).await.ok(),
                    provider.get_balance(slot.swapper).await.ok(),
                ),
                Err(_) => (None, None),
            };
            *slot
                .hot_balance_wei
                .lock()
                .expect("wallet hot balance lock poisoned") = hot;
            *slot
                .balance_wei
                .lock()
                .expect("wallet balance lock poisoned") = swapper;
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

    pub fn hot_balance_wei(&self, address: Address) -> Option<U256> {
        self.slots
            .iter()
            .find(|slot| slot.wallet.address == address)
            .and_then(|slot| {
                *slot
                    .hot_balance_wei
                    .lock()
                    .expect("wallet hot balance lock poisoned")
            })
    }

    pub fn slot_for(&self, address: Address) -> Option<&WalletGuard> {
        self.slots
            .iter()
            .find(|slot| slot.wallet.address == address)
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

    #[cfg(test)]
    pub(crate) fn from_test_slots(count: usize) -> Self {
        const KEYS: [&str; 2] = [
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80",
            "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d",
        ];
        let slots = (0..count)
            .map(|index| {
                Arc::new(WalletSlot {
                    wallet: HotWallet::from_key("http://localhost:8545", KEYS[index]).unwrap(),
                    nonce: Arc::new(NonceManager::seed_at(0)),
                    send_lock: ExecSendLock::new(),
                    swapper: Address::from([(index + 1) as u8; 20]),
                    enabled: AtomicBool::new(true),
                    label: hot_wallet_label(index, count),
                    balance_wei: Mutex::new(Some(U256::MAX)),
                    hot_balance_wei: Mutex::new(Some(U256::from(10).pow(U256::from(16)))),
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
        "Hot wallet".to_owned()
    } else {
        format!("Hot wallet {}", index + 1)
    }
}

pub fn swapper_label(index: usize, count: usize) -> String {
    if count <= 1 || index == 0 {
        "Instant swapper".to_owned()
    } else {
        format!("Instant swapper {}", index + 1)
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

pub fn align_swappers(key_count: usize, swapper_count: usize) -> Result<()> {
    if key_count != swapper_count {
        bail!(
            "SWAPPER_V4S length ({swapper_count}) must match HOT_WALLET_KEYS length ({key_count})"
        );
    }
    Ok(())
}

fn rpc_url(cfg: &Config) -> Result<&str> {
    if !cfg.alchemy_rpc.trim().is_empty() {
        Ok(&cfg.alchemy_rpc)
    } else if !cfg.public_rpc.trim().is_empty() {
        Ok(&cfg.public_rpc)
    } else {
        bail!("live mode requires ALCHEMY_RPC or PUBLIC_RPC")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::U256;

    #[test]
    fn labels_lock_hot_wallet_copy() {
        assert_eq!(hot_wallet_label(0, 1), "Hot wallet");
        assert_eq!(swapper_label(0, 1), "Instant swapper");
        assert_eq!(hot_wallet_label(1, 2), "Hot wallet 2");
        assert_eq!(swapper_label(1, 2), "Instant swapper 2");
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
    fn swapper_len_mismatch_rejected() {
        assert!(align_swappers(2, 1).is_err());
    }

    #[test]
    fn pick_ready_skips_stuck() {
        let pool = WalletPool::from_test_slots(2);
        pool.slots[0].nonce.mark_stuck(7, None, false);
        let g = pool.pick_ready(U256::ZERO).unwrap();
        assert_eq!(g.wallet.address, pool.slots[1].wallet.address);
    }

    #[test]
    fn recovery_selects_slot_matching_stored_wallet() {
        let pool = WalletPool::from_test_slots(2);
        let stored_wallet = pool.slots[1].wallet.address;

        let recovered = pool.slot_for_position_wallet(Some(stored_wallet)).unwrap();

        assert!(!Arc::ptr_eq(&pool.slots[0].nonce, &pool.slots[1].nonce));
        assert!(Arc::ptr_eq(&recovered, &pool.slots[1]));
        assert!(!Arc::ptr_eq(&recovered, &pool.slots[0]));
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
}
