use crate::exec::{ExecLockGuard, ExecSendLock};
use crate::nonce::NonceManager;
use crate::wallet::HotWallet;
use alloy::primitives::{utils::format_ether, Address, U256};
use alloy::providers::Provider;
use alloy::sol;
use alloy::transports::http::{reqwest::Client, Http};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

const BALANCE_RPC_TIMEOUT: Duration = Duration::from_secs(2);

sol! {
    #[sol(rpc)]
    contract IERC20Balance {
        function balanceOf(address account) external view returns (uint256);
    }
}

pub struct WalletSlot {
    pub wallet: Arc<HotWallet>,
    pub nonce: Arc<NonceManager>,
    pub send_lock: ExecSendLock,
}

pub struct WalletPool {
    slots: Vec<WalletSlot>,
}

pub struct WalletGuard<'a> {
    pub slot: &'a WalletSlot,
    reserved: Option<ExecLockGuard>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WalletSlotStatus {
    pub address: Address,
    pub busy: bool,
    pub nonce: u64,
    pub native_eth: Option<f64>,
    pub weth: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapperStatus {
    pub address: Address,
    pub native_eth: Option<f64>,
    pub weth: Option<f64>,
}

impl WalletPool {
    pub async fn from_keys(keys: &[String], cheap: &str, exec: &str) -> Result<Self> {
        ensure!(
            !keys.is_empty(),
            "HOT_WALLET_KEYS must contain at least one key"
        );
        let mut slots = Vec::with_capacity(keys.len());
        for key in keys {
            let wallet = Arc::new(HotWallet::from_key_with_urls(cheap, exec, exec, key)?);
            let nonce = Arc::new(NonceManager::seed(wallet.as_ref()).await?);
            slots.push(WalletSlot {
                wallet,
                nonce,
                send_lock: ExecSendLock::new(),
            });
        }
        Ok(Self { slots })
    }

    pub fn from_slots(slots: Vec<WalletSlot>) -> Result<Self> {
        ensure!(!slots.is_empty(), "wallet pool requires at least one slot");
        Ok(Self { slots })
    }

    pub fn new_for_test(slots: Vec<WalletSlot>) -> Result<Self> {
        Self::from_slots(slots)
    }

    pub async fn acquire(&self) -> WalletGuard<'_> {
        loop {
            for slot in &self.slots {
                if let Some(reserved) = slot.send_lock.try_lock_owned() {
                    return WalletGuard {
                        slot,
                        reserved: Some(reserved),
                    };
                }
            }
            let reserved = self.slots[0].send_lock.lock_owned().await;
            return WalletGuard {
                slot: &self.slots[0],
                reserved: Some(reserved),
            };
        }
    }

    pub fn first(&self) -> &WalletSlot {
        &self.slots[0]
    }

    pub fn status(&self) -> Vec<WalletSlotStatus> {
        self.slots.iter().map(slot_status).collect()
    }

    pub async fn status_with_balances(&self, weth: Address) -> Vec<WalletSlotStatus> {
        let mut rows = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let mut row = slot_status(slot);
            // Dashboard polls /health every few seconds — use exec, not the
            // 2s-timeout cheap public RPC, so chips actually fill.
            if let Ok(provider) = slot.wallet.exec_provider() {
                row.native_eth = read_native(&provider, slot.wallet.address).await;
                row.weth = read_erc20(&provider, weth, slot.wallet.address).await;
            }
            rows.push(row);
        }
        rows
    }

    pub async fn swapper_status(&self, swapper: Address, weth: Address) -> SwapperStatus {
        let (native_eth, weth_bal) = match self
            .slots
            .first()
            .and_then(|slot| slot.wallet.exec_provider().ok())
        {
            Some(provider) => (
                read_native(&provider, swapper).await,
                read_erc20(&provider, weth, swapper).await,
            ),
            None => (None, None),
        };
        SwapperStatus {
            address: swapper,
            native_eth,
            weth: weth_bal,
        }
    }
}

fn slot_status(slot: &WalletSlot) -> WalletSlotStatus {
    WalletSlotStatus {
        address: slot.wallet.address,
        busy: slot.send_lock.is_busy(),
        nonce: slot.nonce.peek_next(),
        native_eth: None,
        weth: None,
    }
}

pub(crate) fn wei_to_eth(wei: U256) -> f64 {
    format_ether(wei).parse().unwrap_or(0.0)
}

async fn read_native(provider: &impl Provider<Http<Client>>, address: Address) -> Option<f64> {
    timeout(BALANCE_RPC_TIMEOUT, provider.get_balance(address))
        .await
        .ok()?
        .ok()
        .map(wei_to_eth)
}

async fn read_erc20(
    provider: &impl Provider<Http<Client>>,
    token: Address,
    holder: Address,
) -> Option<f64> {
    timeout(
        BALANCE_RPC_TIMEOUT,
        IERC20Balance::new(token, provider).balanceOf(holder).call(),
    )
    .await
    .ok()?
    .ok()
    .map(|out| wei_to_eth(out._0))
}

impl<'a> WalletGuard<'a> {
    pub fn take_reserved_lock(&mut self) -> ExecLockGuard {
        self.reserved
            .take()
            .expect("wallet guard lock already taken")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seed: u8) -> String {
        let mut bytes = [0u8; 32];
        bytes[31] = seed.max(1);
        format!("0x{}", hex::encode(bytes))
    }

    #[tokio::test]
    async fn wallet_pool_two_slots_have_distinct_nonce_managers() {
        let slot_a = WalletSlot {
            wallet: Arc::new(HotWallet::from_key("http://localhost:8545", &key(1)).unwrap()),
            nonce: Arc::new(NonceManager::seed_at(1)),
            send_lock: ExecSendLock::new(),
        };
        let slot_b = WalletSlot {
            wallet: Arc::new(HotWallet::from_key("http://localhost:8545", &key(2)).unwrap()),
            nonce: Arc::new(NonceManager::seed_at(7)),
            send_lock: ExecSendLock::new(),
        };
        let pool = WalletPool::new_for_test(vec![slot_a, slot_b]).unwrap();

        let first = pool.acquire().await;
        let second = pool.acquire().await;

        let first_next = first.slot.nonce.peek_next();
        let second_next = second.slot.nonce.peek_next();
        assert_ne!(first_next, second_next);
        assert!(
            matches!((first_next, second_next), (1, 7) | (7, 1)),
            "expected test seed nonces 1 and 7, got {first_next} and {second_next}"
        );
    }

    #[test]
    fn wallet_slot_status_json_keeps_full_address_and_optional_balances() {
        let status = WalletSlotStatus {
            address: Address::from([0xab; 20]),
            busy: false,
            nonce: 3,
            native_eth: Some(0.0123),
            weth: None,
        };
        let json = serde_json::to_value(&status).unwrap();
        let address = json["address"].as_str().unwrap();
        assert!(address.starts_with("0x"));
        assert_eq!(address.len(), 42);
        assert_eq!(json["native_eth"], serde_json::json!(0.0123));
        assert!(json["weth"].is_null());
    }

    #[test]
    fn swapper_status_json_keeps_address_and_optional_balances() {
        let status = SwapperStatus {
            address: Address::from([0xc7; 20]),
            native_eth: Some(1.5),
            weth: Some(0.25),
        };
        let json = serde_json::to_value(&status).unwrap();
        let address = json["address"].as_str().unwrap();
        assert!(address.starts_with("0x"));
        assert_eq!(address.len(), 42);
        assert_eq!(json["native_eth"], serde_json::json!(1.5));
        assert_eq!(json["weth"], serde_json::json!(0.25));
    }

    #[test]
    fn dashboard_balances_read_from_exec_not_cheap() {
        let src = include_str!("pool.rs");
        let status_fn = src
            .split("pub async fn status_with_balances")
            .nth(1)
            .unwrap()
            .split("pub async fn swapper_status")
            .next()
            .unwrap();
        assert!(
            status_fn.contains("exec_provider"),
            "wallet chips must read balances on exec"
        );
        assert!(
            !status_fn.contains("wallet.provider()"),
            "cheap public RPC times out too often for /health"
        );
        let swapper_fn = src
            .split("pub async fn swapper_status")
            .nth(1)
            .unwrap()
            .split("fn slot_status")
            .next()
            .unwrap();
        assert!(
            swapper_fn.contains("exec_provider"),
            "swapper chip must read balances on exec"
        );
    }
}
