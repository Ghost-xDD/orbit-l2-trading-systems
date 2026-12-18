use crate::feed::FeedTx;
use alloy::primitives::{keccak256, Address, B256, I256, U256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::rpc::types::{Log, TransactionReceipt};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::time::{sleep, Duration};

pub const INITIALIZE_TOPIC0: B256 =
    alloy::primitives::b256!("dd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438");

pub const MULTICALL3: Address = alloy::primitives::address!(
    "0xca11bde05977b3631167028862be2a173976ca11"
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolKey {
    pub currency0: Address,
    pub currency1: Address,
    pub fee: u32,
    pub tick_spacing: i32,
    pub hooks: Address,
}

impl PoolKey {
    pub fn derive_pool_id(&self) -> Option<B256> {
        let mut buf = Vec::with_capacity(32 * 5);
        buf.extend_from_slice(self.currency0.into_word().as_slice());
        buf.extend_from_slice(self.currency1.into_word().as_slice());
        buf.extend_from_slice(&U256::from(self.fee).to_be_bytes::<32>());
        let tick_word = I256::try_from(self.tick_spacing).ok()?;
        buf.extend_from_slice(&tick_word.to_be_bytes::<32>());
        buf.extend_from_slice(self.hooks.into_word().as_slice());
        Some(keccak256(buf))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstantLaunch {
    pub token: Address,
    pub pool_key: PoolKey,
    pub pool_id: B256,
    pub launcher_tx: B256,
    pub sender: Address,
}

pub fn looks_like_instant(tx: &FeedTx, launcher: Address, strategy: Address) -> bool {
    if tx.to == Some(launcher) {
        return true;
    }
    let input = tx.input.as_ref();
    let embedded =
        contains_address_bytes(input, launcher) || contains_address_bytes(input, strategy);
    if !embedded {
        return false;
    }
    tx.to == Some(MULTICALL3) || tx.to.is_none()
}

pub fn decode_initialize_log(log: &Log) -> Option<(B256, PoolKey)> {
    let topics = log.topics();
    if topics.len() < 4 || topics[0] != INITIALIZE_TOPIC0 {
        return None;
    }

    let pool_id = topics[1];
    let currency0 = Address::from_word(topics[2]);
    let currency1 = Address::from_word(topics[3]);
    let data = log.data().data.as_ref();
    if data.len() != 32 * 5 {
        return None;
    }

    let fee = u32::from_be_bytes(data[28..32].try_into().ok()?);
    let tick_spacing = i32::from_be_bytes(data[60..64].try_into().ok()?);
    let hooks = Address::from_slice(&data[76..96]);
    let key = PoolKey {
        currency0,
        currency1,
        fee,
        tick_spacing,
        hooks,
    };
    if key.derive_pool_id() != Some(pool_id) {
        return None;
    }
    Some((pool_id, key))
}

pub async fn resolve_instant_launch(
    rpc: &str,
    tx: &FeedTx,
    pool_manager: Address,
    launcher: Address,
    strategy: Address,
) -> Result<Option<InstantLaunch>> {
    const ATTEMPTS: usize = 8;
    const DELAY_MS: u64 = 250;

    if !looks_like_instant(tx, launcher, strategy) {
        return Ok(None);
    }

    let provider = ProviderBuilder::new().on_http(rpc.parse()?);
    let mut receipt = None;
    for attempt in 0..ATTEMPTS {
        if let Some(found) = provider.get_transaction_receipt(tx.tx_hash).await? {
            receipt = Some(found);
            break;
        }
        if attempt + 1 < ATTEMPTS {
            sleep(Duration::from_millis(DELAY_MS)).await;
        }
    }
    let Some(receipt) = receipt else {
        return Ok(None);
    };

    Ok(extract_instant_launch(tx, &receipt, pool_manager))
}

fn extract_instant_launch(
    tx: &FeedTx,
    receipt: &TransactionReceipt,
    pool_manager: Address,
) -> Option<InstantLaunch> {
    for log in receipt.inner.logs() {
        if log.inner.address != pool_manager {
            continue;
        }
        let Some((pool_id, pool_key)) = decode_initialize_log(log) else {
            continue;
        };
        let token = token_from_pool_key(&pool_key)?;
        return Some(InstantLaunch {
            token,
            pool_key,
            pool_id,
            launcher_tx: tx.tx_hash,
            sender: tx.from,
        });
    }
    None
}

fn token_from_pool_key(pool_key: &PoolKey) -> Option<Address> {
    match (pool_key.currency0.is_zero(), pool_key.currency1.is_zero()) {
        (true, false) => Some(pool_key.currency1),
        (false, true) => Some(pool_key.currency0),
        _ => None,
    }
}

fn contains_address_bytes(haystack: &[u8], needle: Address) -> bool {
    haystack
        .windows(Address::len_bytes())
        .any(|window| window == needle.as_slice())
}
