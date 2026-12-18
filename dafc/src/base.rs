use crate::config::Config;
use crate::detect::{
    arm_candidates_native_dist_recipients_only, decode_native_dist, distributor_base,
};
use crate::feed::FeedTx;
use crate::runtime::RuntimeState;
use crate::store::Store;
use crate::types::{ExitMode, HopperConfig, HopperSource};
use alloy::primitives::Address;
use alloy::providers::{Provider, ProviderBuilder};
use anyhow::{Context, Result};
use tokio::time::{self, Duration};

const BASE_POLL_INTERVAL: Duration = Duration::from_millis(800);
const BASE_BACKFILL_BLOCKS: u64 = 3;

fn base_retry_delay(attempt: u32) -> Duration {
    let secs = 1u64.checked_shl(attempt).unwrap_or(u64::MAX).min(30);
    Duration::from_secs(secs)
}

pub async fn run_base_arm_forever(cfg: Config, runtime: RuntimeState, store: Store) {
    let mut failures = 0u32;
    loop {
        match run_base_arm_poll_loop(&cfg, &runtime, &store).await {
            Ok(()) => failures = 0,
            Err(error) => {
                runtime.set_base_feed_healthy(false);
                let delay = base_retry_delay(failures);
                failures = failures.saturating_add(1);
                tracing::warn!(
                    ?error,
                    delay_secs = delay.as_secs(),
                    "base arm loop failed; retrying"
                );
                time::sleep(delay).await;
            }
        }
    }
}

pub fn arm_candidates_from_base_tx(tx: &FeedTx) -> Vec<Address> {
    if tx.to != Some(distributor_base()) {
        return Vec::new();
    }
    decode_native_dist(tx)
        .map(|dist| arm_candidates_native_dist_recipients_only(&dist))
        .unwrap_or_default()
}

/// Applies `persist_one` per candidate and collects outcomes without short-circuiting.
pub(crate) fn persist_candidate_results<F, E>(
    candidates: &[Address],
    mut persist_one: F,
) -> Vec<std::result::Result<(), E>>
where
    F: FnMut(Address) -> std::result::Result<(), E>,
{
    candidates
        .iter()
        .copied()
        .map(|addr| persist_one(addr))
        .collect()
}

async fn run_base_arm_poll_loop(cfg: &Config, runtime: &RuntimeState, store: &Store) -> Result<()> {
    let provider =
        ProviderBuilder::new().on_http(cfg.base_rpc.parse().context("parse BASE_RPC url")?);
    let mut cursor = provider
        .get_block_number()
        .await
        .context("read Base head")?
        .saturating_sub(BASE_BACKFILL_BLOCKS);
    runtime.set_base_feed_healthy(true);

    loop {
        time::sleep(BASE_POLL_INTERVAL).await;
        let latest = match provider.get_block_number().await {
            Ok(latest) => {
                runtime.set_base_feed_healthy(true);
                latest
            }
            Err(error) => {
                runtime.set_base_feed_healthy(false);
                tracing::debug!(?error, "base head fetch failed");
                continue;
            }
        };

        while cursor <= latest {
            let block = match provider.get_block_by_number(cursor.into(), true).await {
                Ok(block) => block,
                Err(error) => {
                    runtime.set_base_feed_healthy(false);
                    tracing::debug!(?error, block = cursor, "base block fetch failed");
                    break;
                }
            };
            if let Some(block) = block {
                for tx in block.transactions.into_transactions() {
                    let feed_tx = FeedTx {
                        tx_hash: tx.hash,
                        from: tx.from,
                        to: tx.to,
                        input: tx.input.clone(),
                        value: tx.value,
                        timestamp: None,
                    };
                    let arm_candidates = arm_candidates_from_base_tx(&feed_tx);
                    for addr in arm_candidates {
                        if let Err(error) =
                            persist_base_hopper(addr, tx.from, runtime, store).await
                        {
                            tracing::warn!(?error, %addr, "base hopper persist failed");
                        }
                    }
                }
            }
            cursor = cursor.saturating_add(1);
        }
    }
}

async fn persist_base_hopper(
    addr: Address,
    source_addr: Address,
    runtime: &RuntimeState,
    store: &Store,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let snapshot = runtime.snapshot();
    let defaults = snapshot.defaults.clone();
    let existing = snapshot.hoppers.get(&addr).cloned();
    let hopper = existing.unwrap_or(HopperConfig {
        address: addr,
        enabled: true,
        buy_weth: defaults.buy_weth,
        gas_gwei: None,
        mode: ExitMode::Scalp,
        exit: defaults.exit.clone(),
        source: HopperSource::Rail,
        last_seen_unix: now,
        last_launch: None,
        chain: "base".to_owned(),
    });

    let hopper = HopperConfig {
        last_seen_unix: now,
        chain: "base".to_owned(),
        ..hopper
    };
    store.upsert_hopper(&hopper).await?;
    runtime.upsert_hopper(hopper);
    store
        .append_event(
            "native_dist",
            &format!("base arm {} via {}", addr, source_addr),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Bytes, B256, U256};

    fn native_dist_tail(recips: &[Address], amount: u8) -> Vec<u8> {
        let amount_offset = 3 + recips.len();
        let mut tail = vec![0u8; 32 * (amount_offset + 1 + recips.len())];
        tail[31] = 0x40;
        tail[63] = (32 * amount_offset) as u8;
        tail[95] = recips.len() as u8;
        for (i, recip) in recips.iter().enumerate() {
            tail[108 + i * 32..128 + i * 32].copy_from_slice(recip.as_slice());
        }
        tail[32 * amount_offset + 31] = recips.len() as u8;
        U256::from(amount)
            .to_be_bytes::<32>()
            .iter()
            .enumerate()
            .for_each(|(i, b)| tail[32 * (amount_offset + 1) + i] = *b);
        tail
    }

    fn base_native_dist_tx(caller: Address, recips: &[Address]) -> FeedTx {
        let mut input = crate::detect::NATIVE_DIST.to_vec();
        input.extend(native_dist_tail(recips, 1));
        FeedTx {
            tx_hash: B256::ZERO,
            from: caller,
            to: Some(distributor_base()),
            input: Bytes::from(input),
            value: U256::ZERO,
            timestamp: None,
        }
    }

    #[test]
    fn base_retry_delay_grows_and_caps() {
        assert_eq!(base_retry_delay(0), Duration::from_secs(1));
        assert_eq!(base_retry_delay(1), Duration::from_secs(2));
        assert_eq!(base_retry_delay(5), Duration::from_secs(30));
        assert_eq!(base_retry_delay(10), Duration::from_secs(30));
    }

    #[test]
    fn base_native_dist_uses_same_decoder() {
        let caller: Address = "0xa307efe348e836ac45c2acba0bfd2d8146573c1a"
            .parse()
            .unwrap();
        let recip: Address = "0x900a2351c8cde743153eca10ea2565c74885a628"
            .parse()
            .unwrap();
        let tx = base_native_dist_tx(caller, &[recip]);

        let candidates = arm_candidates_from_base_tx(&tx);
        assert!(candidates.contains(&recip));
        assert!(!candidates.contains(&distributor_base()));
    }

    #[test]
    fn base_native_dist_arms_recipients_but_not_caller() {
        let caller: Address = "0xa307efe348e836ac45c2acba0bfd2d8146573c1a"
            .parse()
            .unwrap();
        let recip1: Address = "0x900a2351c8cde743153eca10ea2565c74885a628"
            .parse()
            .unwrap();
        let recip2: Address = "0x9d09d20b9a0a2e3110f49c28baaf7cf7efe6c6ac"
            .parse()
            .unwrap();
        let tx = base_native_dist_tx(caller, &[recip1, recip2]);

        let candidates = arm_candidates_from_base_tx(&tx);
        assert!(!candidates.contains(&caller));
        assert!(candidates.contains(&recip1));
        assert!(candidates.contains(&recip2));
    }

    #[test]
    fn persist_errors_do_not_skip_remaining_candidates() {
        let caller: Address = "0xa307efe348e836ac45c2acba0bfd2d8146573c1a"
            .parse()
            .unwrap();
        let recip1: Address = "0x900a2351c8cde743153eca10ea2565c74885a628"
            .parse()
            .unwrap();
        let recip2: Address = "0x9d09d20b9a0a2e3110f49c28baaf7cf7efe6c6ac"
            .parse()
            .unwrap();
        let candidates = arm_candidates_from_base_tx(&base_native_dist_tx(
            caller,
            &[recip1, recip2],
        ));
        let mut calls = Vec::new();
        let results = persist_candidate_results(&candidates, |addr| {
            calls.push(addr);
            if addr == recip1 {
                Err("persist failed")
            } else {
                Ok(())
            }
        });

        assert_eq!(calls.len(), candidates.len());
        assert!(results.iter().any(|r| r.is_err()));
        assert!(results.iter().any(|r| r.is_ok()));
        assert!(calls.contains(&recip1));
        assert!(calls.contains(&recip2));
    }

    #[tokio::test]
    async fn persist_base_hopper_preserves_arm_now_hoppers() {
        let store = crate::store::Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let arm_only = Address::from([0x11; 20]);
        let recip: Address = "0x900a2351c8cde743153eca10ea2565c74885a628"
            .parse()
            .unwrap();
        let caller: Address = "0xa307efe348e836ac45c2acba0bfd2d8146573c1a"
            .parse()
            .unwrap();
        runtime.arm_now(arm_only, HopperSource::Rail, chrono::Utc::now().timestamp());

        persist_base_hopper(recip, caller, &runtime, &store)
            .await
            .unwrap();

        let snap = runtime.snapshot();
        assert!(snap.hot.contains(&arm_only));
        assert!(snap.hot.contains(&recip));
        assert_eq!(snap.hoppers.get(&recip).unwrap().chain, "base");
    }
}
