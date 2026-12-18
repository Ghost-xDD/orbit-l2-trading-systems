use crate::config::Config;
use crate::detect::factory::{
    classify_factory, token_from_address_call, FactoryOp, PONS_V2_CREATE_POOL, PONS_V2_GRADUATE,
    PONS_V2_LAUNCH_AND_BUY, PONS_V2_LAUNCH_AND_BUY_ADDR,
};
use crate::feed::{run_feed_forever, FeedTx};
use crate::runtime::RuntimeState;
use crate::wallet::{cheap_http, cheap_rpc_url};
use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const FEED_QUEUE_CAPACITY: usize = 256;
const RPC_POLL_INTERVAL: Duration = Duration::from_secs(2);
pub const RPC_BACKFILL_BLOCKS: u64 = 2;
pub const FEED_UNHEALTHY_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    LaunchToken {
        from: Address,
        input: alloy::primitives::Bytes,
        tx_hash: B256,
    },
    CreatePool {
        token: Address,
    },
    Graduate {
        token: Option<Address>,
        input: alloy::primitives::Bytes,
        tx_hash: B256,
    },
}

pub fn feed_tx_to_watch_event(tx: &FeedTx, factory: Address) -> Option<WatchEvent> {
    match classify_factory(tx, factory) {
        FactoryOp::Launch => Some(WatchEvent::LaunchToken {
            from: tx.from,
            input: tx.input.clone(),
            tx_hash: tx.tx_hash,
        }),
        FactoryOp::CreatePool => {
            let token = token_from_address_call(tx.input.as_ref())?;
            Some(WatchEvent::CreatePool { token })
        }
        FactoryOp::Graduate => {
            let token = token_from_address_call(tx.input.as_ref());
            Some(WatchEvent::Graduate {
                token,
                input: tx.input.clone(),
                tx_hash: tx.tx_hash,
            })
        }
        FactoryOp::Other => None,
    }
}

pub fn rpc_fallback_should_crawl(
    feed_healthy: bool,
    unhealthy_for: Duration,
    ever_healthy: bool,
) -> bool {
    ever_healthy && !feed_healthy && unhealthy_for >= FEED_UNHEALTHY_GRACE
}

pub fn rpc_fallback_resume_cursor(latest: u64, backfill: u64) -> u64 {
    latest.saturating_sub(backfill)
}

pub fn fallback_tx_interesting(to: Option<Address>, input: &[u8], factory: Address) -> bool {
    if input.len() < 4 {
        return false;
    }
    if to == Some(PONS_V2_LAUNCH_AND_BUY_ADDR) {
        return input[0..4] == PONS_V2_LAUNCH_AND_BUY;
    }
    if to != Some(factory) {
        return false;
    }
    let selector = &input[0..4];
    crate::detect::create2::is_launch_selector(input)
        || selector == PONS_V2_CREATE_POOL
        || selector == PONS_V2_GRADUATE
}

pub async fn run_watcher(cfg: Config, runtime: RuntimeState, out: mpsc::Sender<WatchEvent>) {
    let factory = cfg.pons_v2_factory;
    let (feed_tx, mut feed_rx) = mpsc::channel(FEED_QUEUE_CAPACITY);

    let feed_filter = Arc::new(move |_from: Address, to: Option<Address>| {
        to == Some(factory) || to == Some(PONS_V2_LAUNCH_AND_BUY_ADDR)
    });
    let feed_cfg = cfg.clone();
    let feed_health = runtime.clone();
    tokio::spawn(async move {
        run_feed_forever(
            feed_cfg.sequencer_feed_ws.clone(),
            feed_filter,
            feed_tx,
            feed_health,
        )
        .await;
    });

    let rpc_cfg = cfg.clone();
    let rpc_runtime = runtime.clone();
    let rpc_out = out.clone();
    tokio::spawn(async move {
        if let Err(error) = run_rpc_fallback_forever(rpc_cfg, rpc_runtime, rpc_out).await {
            tracing::warn!(?error, "rpc fallback exited");
        }
    });

    while let Some(tx) = feed_rx.recv().await {
        emit_watch_event(&tx, factory, &out).await;
    }
}

async fn emit_watch_event(tx: &FeedTx, factory: Address, out: &mpsc::Sender<WatchEvent>) {
    if let Some(event) = feed_tx_to_watch_event(tx, factory) {
        let _ = out.send(event).await;
    }
}

async fn run_rpc_fallback_forever(
    cfg: Config,
    runtime: RuntimeState,
    out: mpsc::Sender<WatchEvent>,
) -> Result<()> {
    let rpc = cheap_rpc_url(&cfg)
        .context("no RPC for fallback")?
        .to_owned();
    let provider = cheap_http(&rpc)?;
    let factory = cfg.pons_v2_factory;
    let mut ever_healthy = false;
    let mut unhealthy_since: Option<Instant> = None;
    let mut cursor_armed = false;
    let mut cursor = 0u64;

    loop {
        tokio::time::sleep(RPC_POLL_INTERVAL).await;
        let feed_healthy = runtime.snapshot().feed_healthy;
        if feed_healthy {
            ever_healthy = true;
            unhealthy_since = None;
            cursor_armed = false;
            continue;
        }
        let unhealthy_for = match unhealthy_since {
            Some(since) => since.elapsed(),
            None => {
                unhealthy_since = Some(Instant::now());
                Duration::ZERO
            }
        };
        if !rpc_fallback_should_crawl(feed_healthy, unhealthy_for, ever_healthy) {
            continue;
        }
        if !cursor_armed {
            tracing::debug!(role = "cheap", method = "eth_blockNumber", "rpc");
            match provider.get_block_number().await {
                Ok(latest) => {
                    cursor = rpc_fallback_resume_cursor(latest, RPC_BACKFILL_BLOCKS);
                    cursor_armed = true;
                }
                Err(error) => {
                    tracing::debug!(
                        role = "cheap",
                        method = "eth_blockNumber",
                        ?error,
                        "rpc fallback head failed"
                    );
                    continue;
                }
            }
        }
        tracing::debug!(role = "cheap", method = "eth_blockNumber", "rpc");
        let latest = match provider.get_block_number().await {
            Ok(n) => n,
            Err(error) => {
                tracing::debug!(
                    role = "cheap",
                    method = "eth_blockNumber",
                    ?error,
                    "rpc fallback head failed"
                );
                continue;
            }
        };
        while cursor <= latest {
            tracing::debug!(role = "cheap", method = "eth_getBlockByNumber", "rpc");
            if let Ok(Some(block)) = provider.get_block_by_number(cursor.into(), true).await {
                for tx in block.transactions.into_transactions() {
                    if !fallback_tx_interesting(tx.to, tx.input.as_ref(), factory) {
                        continue;
                    }
                    let feed = FeedTx {
                        tx_hash: tx.hash,
                        from: tx.from,
                        to: tx.to,
                        input: tx.input.clone(),
                        value: tx.value,
                        timestamp: None,
                    };
                    emit_watch_event(&feed, factory, &out).await;
                }
            }
            cursor = cursor.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::factory::{PONS_V2_LAUNCH, PONS_V2_LAUNCH_EXEMPTIONS, PONS_V2_LAUNCH_FOR};
    use alloy::primitives::{Bytes, U256};

    fn factory() -> Address {
        "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e"
            .parse()
            .unwrap()
    }

    fn feed_tx(to: Address, input: Bytes) -> FeedTx {
        FeedTx {
            tx_hash: B256::ZERO,
            from: Address::from([1; 20]),
            to: Some(to),
            input,
            value: U256::ZERO,
            timestamp: None,
        }
    }

    fn address_call_input(selector: [u8; 4], token: Address) -> Bytes {
        let mut input = selector.to_vec();
        input.extend_from_slice(&[0u8; 12]);
        input.extend_from_slice(token.as_slice());
        Bytes::from(input)
    }

    #[test]
    fn create_graduated_pool_on_feed_emits_create_pool_with_token() {
        let factory_addr = factory();
        let token: Address = "0x1234567890123456789012345678901234567890"
            .parse()
            .unwrap();
        let tx = feed_tx(factory_addr, address_call_input(PONS_V2_CREATE_POOL, token));
        assert_eq!(
            feed_tx_to_watch_event(&tx, factory_addr),
            Some(WatchEvent::CreatePool { token })
        );
    }

    #[test]
    fn launch_token_on_feed_emits_launch_token() {
        let factory_addr = factory();
        let input = Bytes::from(PONS_V2_LAUNCH.to_vec());
        let tx = feed_tx(factory_addr, input.clone());
        assert_eq!(
            feed_tx_to_watch_event(&tx, factory_addr),
            Some(WatchEvent::LaunchToken {
                from: Address::from([1; 20]),
                input,
                tx_hash: B256::ZERO,
            })
        );
    }

    #[test]
    fn non_factory_recipient_is_ignored() {
        let factory_addr = factory();
        let other: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let tx = feed_tx(other, Bytes::from(PONS_V2_LAUNCH.to_vec()));
        assert_eq!(feed_tx_to_watch_event(&tx, factory_addr), None);
    }

    #[test]
    fn fallback_idle_when_feed_healthy() {
        assert!(!rpc_fallback_should_crawl(true, Duration::ZERO, true));
        assert!(!rpc_fallback_should_crawl(
            true,
            Duration::from_secs(60),
            true
        ));
    }

    #[test]
    fn fallback_waits_five_seconds_after_unhealthy() {
        assert!(!rpc_fallback_should_crawl(
            false,
            Duration::from_secs(4),
            true
        ));
        assert!(rpc_fallback_should_crawl(
            false,
            Duration::from_secs(5),
            true
        ));
    }

    #[test]
    fn graduate_on_feed_emits_graduate_with_token_when_known() {
        let factory_addr = factory();
        let token: Address = "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
            .parse()
            .unwrap();
        let input = address_call_input(PONS_V2_GRADUATE, token);
        let tx = feed_tx(factory_addr, input.clone());
        assert_eq!(
            feed_tx_to_watch_event(&tx, factory_addr),
            Some(WatchEvent::Graduate {
                token: Some(token),
                input,
                tx_hash: B256::ZERO,
            })
        );
    }

    #[test]
    fn fallback_does_not_crawl_before_feed_was_ever_healthy() {
        assert!(!rpc_fallback_should_crawl(
            false,
            Duration::from_secs(60),
            false
        ));
    }

    #[test]
    fn fallback_resume_cursor_only_backfills_two_blocks() {
        assert_eq!(rpc_fallback_resume_cursor(100, 2), 98);
        assert_eq!(rpc_fallback_resume_cursor(1, 2), 0);
    }

    #[test]
    fn fallback_loop_idles_while_feed_healthy() {
        let src = include_str!("watcher.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("watcher production source");
        assert!(
            src.contains("if feed_healthy") && src.contains("continue"),
            "fallback must idle when feed is healthy"
        );
    }

    #[test]
    fn fallback_tx_interesting_matches_factory_launch_and_create_pool() {
        let factory_addr = factory();
        assert!(fallback_tx_interesting(
            Some(factory_addr),
            &PONS_V2_LAUNCH,
            factory_addr
        ));
        assert!(fallback_tx_interesting(
            Some(factory_addr),
            &PONS_V2_LAUNCH_EXEMPTIONS,
            factory_addr
        ));
        assert!(fallback_tx_interesting(
            Some(factory_addr),
            &PONS_V2_LAUNCH_FOR,
            factory_addr
        ));
        assert!(fallback_tx_interesting(
            Some(factory_addr),
            &PONS_V2_CREATE_POOL,
            factory_addr
        ));
        assert!(!fallback_tx_interesting(
            Some(factory_addr),
            &[0xde, 0xad, 0xbe, 0xef],
            factory_addr
        ));
        assert!(!fallback_tx_interesting(
            Some(Address::from([9; 20])),
            &PONS_V2_LAUNCH,
            factory_addr
        ));
        let helper: Address = "0xe33E9E479dF8802cb0866d5d05258bEc4cF62948"
            .parse()
            .unwrap();
        assert!(fallback_tx_interesting(
            Some(helper),
            &[0xf8, 0x5f, 0x8e, 0x41],
            factory_addr
        ));
        assert!(!fallback_tx_interesting(
            Some(helper),
            &PONS_V2_CREATE_POOL,
            factory_addr
        ));
    }

    #[test]
    fn launch_and_buy_on_feed_emits_launch_token() {
        let factory_addr = factory();
        let helper: Address = "0xe33E9E479dF8802cb0866d5d05258bEc4cF62948"
            .parse()
            .unwrap();
        let input = Bytes::from([0xf8, 0x5f, 0x8e, 0x41].to_vec());
        let tx = feed_tx(helper, input.clone());
        assert_eq!(
            feed_tx_to_watch_event(&tx, factory_addr),
            Some(WatchEvent::LaunchToken {
                from: Address::from([1; 20]),
                input,
                tx_hash: B256::ZERO,
            })
        );
    }
}
