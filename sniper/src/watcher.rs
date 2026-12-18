use crate::config::Config;
use crate::detect::{
    classify_drip, classify_hopper_out, decode_initialize_log, looks_like_instant,
    resolve_instant_launch, AttemptDedup, DripDecision, HopperOut, InstantLaunch, INITIALIZE_TOPIC0,
};
use crate::feed::{run_feed_forever, FeedTx};
use crate::runtime::RuntimeState;
use crate::store::Store;
use crate::types::{DetectSource, ExitMode, SenderConfig, SenderSource};
use alloy::network::Ethereum;
use alloy::primitives::{Address, B256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::rpc::types::{BlockNumberOrTag, Filter, Log};
use alloy::transports::Transport;
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const CODE_CHECK_TIMEOUT: Duration = Duration::from_millis(200);
const FEED_QUEUE_CAPACITY: usize = 256;
const RPC_POLL_INTERVAL: Duration = Duration::from_secs(2);
const RPC_BACKFILL_BLOCKS: u64 = 2;
static EMPTY_CODE_RPC_URL_LOG: Once = Once::new();

fn rpc_poll_backoff(attempt: u32) -> Duration {
    let secs = 1u64.checked_shl(attempt).unwrap_or(u64::MAX).min(30);
    Duration::from_secs(secs)
}

#[derive(Debug, PartialEq, Eq)]
enum LaunchResolution {
    Matched(InstantLaunch),
    NotMatched,
    ReceiptPending,
}

#[derive(Debug, Clone, PartialEq)]
enum DripApply {
    EnableSender { from: Address, to: Address, eth: f64 },
    WatchHopper { from: Address, to: Address, eth: f64 },
}

fn rpc_poll_cursor(latest: u64, cursor: u64, pending_blocks: impl Iterator<Item = u64>) -> u64 {
    pending_blocks
        .min()
        .map(|block| block.min(cursor))
        .unwrap_or_else(|| latest.saturating_add(1))
}

#[derive(Debug, Clone)]
pub struct LaunchEvent {
    pub launch: InstantLaunch,
    pub detect_source: DetectSource,
    pub detected_at: Instant,
}

pub async fn run_watcher(
    cfg: Config,
    runtime: RuntimeState,
    store: Store,
    out: mpsc::Sender<LaunchEvent>,
) {
    let dedup = Arc::new(AttemptDedup::new());
    let (feed_tx, mut feed_rx) = mpsc::channel(FEED_QUEUE_CAPACITY);

    let feed_runtime = runtime.clone();
    let feed_filter = Arc::new(move |sender: Address| feed_runtime.watch_set().contains(&sender));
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
    let rpc_store = store.clone();
    let rpc_dedup = Arc::clone(&dedup);
    let rpc_out = out.clone();
    tokio::spawn(async move {
        if let Err(error) =
            run_rpc_fallback_forever(rpc_cfg, rpc_runtime, rpc_store, rpc_dedup, rpc_out).await
        {
            tracing::warn!(?error, "rpc fallback stopped");
        }
    });

    while let Some(feed_tx) = feed_rx.recv().await {
        match process_feed_tx(&cfg, &runtime, &store, dedup.as_ref(), &out, feed_tx).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => tracing::debug!(?error, "feed tx resolution failed"),
        }
    }
}

async fn process_feed_tx(
    cfg: &Config,
    runtime: &RuntimeState,
    store: &Store,
    dedup: &AttemptDedup,
    out: &mpsc::Sender<LaunchEvent>,
    feed_tx: FeedTx,
) -> Result<bool> {
    spawn_drip_apply_if_any(cfg, runtime, store, &feed_tx);

    if !looks_like_instant(&feed_tx, cfg.liquidity_launcher, cfg.instant_strategy) {
        return Ok(true);
    }
    let Some(rpc_url) = receipt_rpc_url(cfg) else {
        return Ok(true);
    };
    let Some(launch) = resolve_instant_launch(
        rpc_url,
        &feed_tx,
        cfg.pool_manager,
        cfg.liquidity_launcher,
        cfg.instant_strategy,
    )
    .await?
    else {
        store.increment_detect_misses(&today_utc()).await?;
        return Ok(true);
    };

    if let Some(event) = claim_launch_event(runtime, dedup, launch, DetectSource::Feed) {
        return Ok(out.send(event).await.is_ok());
    }
    Ok(true)
}

fn spawn_drip_apply_if_any(cfg: &Config, runtime: &RuntimeState, store: &Store, tx: &FeedTx) {
    let snapshot = runtime.snapshot();
    let Some(apply) = classify_drip_apply(snapshot.as_ref(), tx) else {
        return;
    };
    let apply_store = store.clone();
    let apply_runtime = runtime.clone();
    let apply_cfg = cfg.clone();
    tokio::spawn(async move {
        if let Err(error) = apply_drip(&apply_store, &apply_runtime, &apply_cfg, apply).await {
            tracing::warn!(?error, "drip apply failed");
        }
    });
}

fn classify_drip_apply(
    snapshot: &crate::runtime::RuntimeSnapshot,
    tx: &FeedTx,
) -> Option<DripApply> {
    if !snapshot.auto_arm_from_drips || tx.value.is_zero() {
        return None;
    }

    let already_sender = tx
        .to
        .and_then(|recipient| snapshot.senders.get(&recipient))
        .is_some_and(|sender| sender.enabled);
    let hubs: Vec<_> = snapshot
        .hubs
        .values()
        .filter(|hub| hub.enabled)
        .map(|hub| hub.address)
        .collect();

    match classify_drip(tx.from, tx.to, tx.value, &hubs, already_sender) {
        DripDecision::EnableSender { to, eth } => Some(DripApply::EnableSender {
            from: tx.from,
            to,
            eth,
        }),
        DripDecision::WatchHopper { to, eth } => Some(DripApply::WatchHopper {
            from: tx.from,
            to,
            eth,
        }),
        DripDecision::Skip(_) => match classify_hopper_out(
            snapshot.hoppers.contains_key(&tx.from),
            tx.to,
            tx.value,
            already_sender,
        ) {
            HopperOut::EnableSender { to, eth } => Some(DripApply::EnableSender {
                from: tx.from,
                to,
                eth,
            }),
            HopperOut::Skip(_) => None,
        },
    }
}

async fn apply_drip(
    store: &Store,
    runtime: &RuntimeState,
    cfg: &Config,
    apply: DripApply,
) -> Result<()> {
    let to = match apply {
        DripApply::EnableSender { to, .. } | DripApply::WatchHopper { to, .. } => to,
    };
    match tokio::time::timeout(CODE_CHECK_TIMEOUT, code_is_contract(cfg, to)).await {
        Ok(Ok(true)) => {
            store
                .append_event("skip", &format!("skipped contract {to}"))
                .await?;
            return Ok(());
        }
        Ok(Ok(false)) => {}
        Ok(Err(error)) => {
            tracing::warn!(%to, ?error, "code-check-failed");
            store
                .append_event("skip", &format!("code-check-failed {to}"))
                .await?;
            return Ok(());
        }
        Err(_) => {
            tracing::warn!(%to, "code-check-failed");
            store
                .append_event("skip", &format!("code-check-failed {to}"))
                .await?;
            return Ok(());
        }
    }

    match apply {
        DripApply::EnableSender { from, to, eth } => {
            enable_drip_sender(store, runtime, from, to, eth).await
        }
        DripApply::WatchHopper { from, to, eth } => watch_hopper(store, runtime, from, to, eth).await,
    }
}

async fn enable_drip_sender(
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    to: Address,
    eth: f64,
) -> Result<()> {
    let snapshot = runtime.snapshot();
    let defaults = snapshot.defaults.clone();
    let label = snapshot
        .hubs
        .get(&from)
        .map(|hub| hub.label.clone())
        .filter(|label| !label.is_empty())
        .or_else(|| {
            snapshot
                .hoppers
                .get(&from)
                .map(|hopper| hopper.via.clone())
                .filter(|label| !label.is_empty())
        })
        .unwrap_or_else(|| format!("{from:#}"));
    let armed_at = chrono::Utc::now();
    let sender = SenderConfig {
        address: to,
        enabled: true,
        buy_weth: defaults.buy_weth,
        gas_gwei: None,
        mode: ExitMode::Hybrid,
        exit: defaults.exit,
        source: SenderSource::Drip,
        drip_from: Some(from),
        drip_eth: Some(eth),
        last_event: Some(format!("{label} · {eth:.2} ETH")),
        armed_at: Some(armed_at),
    };
    store.upsert_sender(&sender).await?;
    store.record_hub_last_out(from, to, eth).await?;
    store
        .append_event("drip", &format!("drip armed {to} from {from} {eth:.2} ETH"))
        .await?;
    runtime.reload_from_store(store).await?;
    tracing::info!(%to, %from, eth, "auto-armed sender from drip");
    Ok(())
}

async fn watch_hopper(
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    to: Address,
    eth: f64,
) -> Result<()> {
    let via = runtime
        .snapshot()
        .hubs
        .get(&from)
        .map(|hub| hub.label.clone())
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| format!("{from:#}"));
    store.upsert_hopper(to, &via, eth).await?;
    store.record_hub_last_out(from, to, eth).await?;
    store
        .append_event("drip", &format!("watch hopper {to} from {from} {eth:.2} ETH"))
        .await?;
    runtime.reload_from_store(store).await?;
    tracing::info!(%to, %from, eth, "watching hopper from hub drip");
    Ok(())
}

async fn code_is_contract(cfg: &Config, address: Address) -> Result<bool> {
    let rpc = if !cfg.alchemy_rpc.trim().is_empty() {
        cfg.alchemy_rpc.trim()
    } else {
        cfg.public_rpc.trim()
    };
    if rpc.is_empty() {
        EMPTY_CODE_RPC_URL_LOG.call_once(|| {
            tracing::warn!("code-check rpc url empty; treating recipients as EOAs");
        });
        return Ok(false);
    }

    let provider = ProviderBuilder::new().on_http(rpc.parse().context("code-check rpc url")?);
    let code = provider.get_code_at(address).await?;
    Ok(!code.is_empty())
}

async fn run_rpc_fallback_forever(
    cfg: Config,
    runtime: RuntimeState,
    store: Store,
    dedup: Arc<AttemptDedup>,
    out: mpsc::Sender<LaunchEvent>,
) -> Result<()> {
    let Some(rpc_url) = receipt_rpc_url(&cfg) else {
        tracing::warn!("rpc fallback disabled: no rpc url configured");
        return Ok(());
    };
    let provider =
        ProviderBuilder::new().on_http(rpc_url.parse().context("parse rpc fallback url")?);
    let mut drip_next_from_block = None;
    let mut next_from_block = None;
    let mut pending_logs: HashMap<B256, Log> = HashMap::new();
    let mut poll_failures = 0u32;

    loop {
        let watch_set = runtime.watch_set();
        if !watch_set.is_empty() {
            if let Err(error) = poll_rpc_drip_txs(
                &provider,
                &cfg,
                &runtime,
                &store,
                &watch_set,
                &mut drip_next_from_block,
            )
            .await
            {
                let delay = rpc_poll_backoff(poll_failures);
                poll_failures = poll_failures.saturating_add(1);
                tracing::warn!(
                    ?error,
                    delay_secs = delay.as_secs(),
                    pending_logs = pending_logs.len(),
                    "rpc fallback drip poll failed; retrying"
                );
                tokio::time::sleep(delay).await;
                continue;
            }
        }

        let watched = runtime.watched_enabled();
        if watched.is_empty() {
            poll_failures = 0;
            tokio::time::sleep(RPC_POLL_INTERVAL).await;
            continue;
        }

        match poll_rpc_logs(
            &provider,
            &cfg,
            &runtime,
            dedup.as_ref(),
            &watched,
            &out,
            &mut next_from_block,
            &mut pending_logs,
        )
        .await
        {
            Ok(false) => return Ok(()),
            Ok(true) => poll_failures = 0,
            Err(error) => {
                let delay = rpc_poll_backoff(poll_failures);
                poll_failures = poll_failures.saturating_add(1);
                tracing::warn!(
                    ?error,
                    delay_secs = delay.as_secs(),
                    pending_logs = pending_logs.len(),
                    "rpc fallback poll failed; retrying"
                );
                tokio::time::sleep(delay).await;
                continue;
            }
        }

        tokio::time::sleep(RPC_POLL_INTERVAL).await;
    }
}

async fn poll_rpc_drip_txs<T, P>(
    provider: &P,
    cfg: &Config,
    runtime: &RuntimeState,
    store: &Store,
    watch_set: &HashSet<Address>,
    next_from_block: &mut Option<u64>,
) -> Result<()>
where
    T: Transport + Clone,
    P: Provider<T, Ethereum>,
{
    let latest = provider.get_block_number().await?;
    let mut block = next_from_block.unwrap_or_else(|| latest.saturating_sub(RPC_BACKFILL_BLOCKS));
    while block <= latest {
        let Some(full_block) = provider.get_block_by_number(block.into(), true).await? else {
            break;
        };
        for tx in full_block.transactions.into_transactions() {
            if !watch_set.contains(&tx.from) {
                continue;
            }
            let feed_tx = FeedTx {
                tx_hash: tx.hash,
                from: tx.from,
                to: tx.to,
                input: tx.input.clone(),
                value: tx.value,
            };
            spawn_drip_apply_if_any(cfg, runtime, store, &feed_tx);
        }
        block = block.saturating_add(1);
    }
    *next_from_block = Some(block);
    Ok(())
}

async fn poll_rpc_logs<T, P>(
    provider: &P,
    cfg: &Config,
    runtime: &RuntimeState,
    dedup: &AttemptDedup,
    watched: &HashSet<Address>,
    out: &mpsc::Sender<LaunchEvent>,
    next_from_block: &mut Option<u64>,
    pending_logs: &mut HashMap<B256, Log>,
) -> Result<bool>
where
    T: Transport + Clone,
    P: Provider<T, Ethereum>,
{
    let latest = provider.get_block_number().await?;
    let cursor = next_from_block.unwrap_or_else(|| latest.saturating_sub(RPC_BACKFILL_BLOCKS));
    let from_block = pending_logs
        .values()
        .filter_map(|log| log.block_number)
        .min()
        .map(|block| block.min(cursor))
        .unwrap_or(cursor);
    if from_block > latest {
        return Ok(true);
    }

    let pending_hashes: HashSet<B256> = pending_logs.keys().copied().collect();
    for tx_hash in pending_hashes {
        let Some(log) = pending_logs.get(&tx_hash).cloned() else {
            continue;
        };
        match resolve_launch_from_log(provider, cfg, &log, watched).await? {
            LaunchResolution::ReceiptPending => {}
            LaunchResolution::NotMatched => {
                pending_logs.remove(&tx_hash);
            }
            LaunchResolution::Matched(launch) => {
                pending_logs.remove(&tx_hash);
                if let Some(event) = claim_launch_event(runtime, dedup, launch, DetectSource::Rpc) {
                    if out.send(event).await.is_err() {
                        return Ok(false);
                    }
                }
            }
        }
    }

    // We prefer mined PoolManager Initialize logs plus receipt.from over mempool/newHeads scanning:
    // logs give the authoritative launch signal, and receipt.from lets us filter to watched senders.
    let filter = Filter::new()
        .address(cfg.pool_manager)
        .event_signature(INITIALIZE_TOPIC0)
        .from_block(BlockNumberOrTag::Number(from_block))
        .to_block(BlockNumberOrTag::Number(latest));
    let logs = provider.get_logs(&filter).await?;

    for log in logs {
        let Some(tx_hash) = log.transaction_hash else {
            continue;
        };
        if pending_logs.contains_key(&tx_hash) {
            continue;
        }
        match resolve_launch_from_log(provider, cfg, &log, watched).await? {
            LaunchResolution::ReceiptPending => {
                pending_logs.insert(tx_hash, log);
            }
            LaunchResolution::NotMatched => {}
            LaunchResolution::Matched(launch) => {
                if let Some(event) = claim_launch_event(runtime, dedup, launch, DetectSource::Rpc) {
                    if out.send(event).await.is_err() {
                        return Ok(false);
                    }
                }
            }
        }
    }

    *next_from_block = Some(rpc_poll_cursor(
        latest,
        from_block,
        pending_logs.values().filter_map(|log| log.block_number),
    ));
    Ok(true)
}

async fn resolve_launch_from_log<T, P>(
    provider: &P,
    cfg: &Config,
    log: &Log,
    watched: &HashSet<Address>,
) -> Result<LaunchResolution>
where
    T: Transport + Clone,
    P: Provider<T, Ethereum>,
{
    let Some(tx_hash) = log.transaction_hash else {
        return Ok(LaunchResolution::NotMatched);
    };
    let Some((pool_id, pool_key)) = decode_initialize_log(log) else {
        return Ok(LaunchResolution::NotMatched);
    };
    let token = match (pool_key.currency0.is_zero(), pool_key.currency1.is_zero()) {
        (true, false) => pool_key.currency1,
        (false, true) => pool_key.currency0,
        _ => return Ok(LaunchResolution::NotMatched),
    };

    let Some(receipt) = provider.get_transaction_receipt(tx_hash).await? else {
        return Ok(LaunchResolution::ReceiptPending);
    };
    if !receipt.status() || !watched.contains(&receipt.from) {
        return Ok(LaunchResolution::NotMatched);
    }
    let Some(transaction) = provider.get_transaction_by_hash(tx_hash).await? else {
        return Ok(LaunchResolution::ReceiptPending);
    };
    let candidate = FeedTx {
        tx_hash,
        from: transaction.from,
        to: transaction.to,
        input: transaction.input,
        value: transaction.value,
    };
    if candidate.from != receipt.from || !rpc_candidate_looks_like_instant(&candidate, cfg) {
        return Ok(LaunchResolution::NotMatched);
    }

    Ok(LaunchResolution::Matched(InstantLaunch {
        token,
        pool_key,
        pool_id,
        launcher_tx: tx_hash,
        sender: receipt.from,
    }))
}

fn rpc_candidate_looks_like_instant(tx: &FeedTx, cfg: &Config) -> bool {
    looks_like_instant(tx, cfg.liquidity_launcher, cfg.instant_strategy)
}

fn claim_launch_event(
    runtime: &RuntimeState,
    dedup: &AttemptDedup,
    launch: InstantLaunch,
    detect_source: DetectSource,
) -> Option<LaunchEvent> {
    let snapshot = runtime.snapshot();
    if !snapshot.armed || snapshot.killed {
        return None;
    }
    let sender = snapshot.senders.get(&launch.sender)?;
    if !sender.enabled {
        return None;
    }
    if !dedup.try_claim(launch.token, launch.sender) {
        return None;
    }

    Some(LaunchEvent {
        launch,
        detect_source,
        detected_at: Instant::now(),
    })
}

fn receipt_rpc_url(cfg: &Config) -> Option<&str> {
    if !cfg.alchemy_rpc.trim().is_empty() {
        Some(cfg.alchemy_rpc.as_str())
    } else if !cfg.public_rpc.trim().is_empty() {
        Some(cfg.public_rpc.as_str())
    } else {
        None
    }
}

fn today_utc() -> String {
    chrono::Utc::now().date_naive().format("%F").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::{AttemptDedup, InstantLaunch, PoolKey};
    use crate::store::{Store, StoredGlobals};
    use crate::types::{default_exit_profile, ExitMode, GlobalDefaults, SenderConfig, SenderSource};
    use alloy::primitives::{Address, B256, Bytes, U256};
    use tempfile::NamedTempFile;
    use tokio::sync::mpsc;

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    fn launch(token: Address, sender: Address) -> InstantLaunch {
        InstantLaunch {
            token,
            pool_key: PoolKey {
                currency0: Address::ZERO,
                currency1: token,
                fee: 0,
                tick_spacing: 60,
                hooks: addr(9),
            },
            pool_id: B256::from([7; 32]),
            launcher_tx: B256::from([8; 32]),
            sender,
        }
    }

    async fn runtime_with_sender(sender: Address) -> RuntimeState {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults::default(),
            })
            .await
            .unwrap();
        store
            .upsert_sender(&SenderConfig {
                address: sender,
                enabled: true,
                buy_weth: 0.1,
                gas_gwei: Some(0.2),
                mode: crate::types::ExitMode::Custom,
                exit: default_exit_profile(),
                source: crate::types::SenderSource::Manual,
                drip_from: None,
                drip_eth: None,
                last_event: None,
                armed_at: None,
            })
            .await
            .unwrap();
        RuntimeState::load_from_store(&store).await.unwrap()
    }

    #[test]
    fn rpc_poll_backoff_grows_and_caps() {
        assert_eq!(rpc_poll_backoff(0), Duration::from_secs(1));
        assert_eq!(rpc_poll_backoff(1), Duration::from_secs(2));
        assert_eq!(rpc_poll_backoff(5), Duration::from_secs(30));
        assert_eq!(rpc_poll_backoff(99), Duration::from_secs(30));
    }

    #[test]
    fn rpc_poll_cursor_waits_for_pending_receipts() {
        assert_eq!(rpc_poll_cursor(100, 95, [90, 92].into_iter()), 90);
        assert_eq!(rpc_poll_cursor(100, 95, std::iter::empty()), 101);
    }

    #[tokio::test]
    async fn dedup_suppresses_duplicate_feed_and_rpc() {
        let sender = addr(1);
        let token = addr(2);
        let runtime = runtime_with_sender(sender).await;
        let dedup = AttemptDedup::new();

        let first = claim_launch_event(&runtime, &dedup, launch(token, sender), DetectSource::Feed);
        assert_eq!(
            first.expect("feed launch should emit").detect_source,
            DetectSource::Feed
        );

        let second = claim_launch_event(&runtime, &dedup, launch(token, sender), DetectSource::Rpc);
        assert!(second.is_none(), "rpc duplicate should be suppressed");
    }

    #[test]
    fn rpc_candidate_rejects_non_instant_v4_init_from_watched_sender() {
        let cfg = Config {
            database_url: "sqlite://unused.db".to_owned(),
            sequencer_feed_ws: String::new(),
            alchemy_ws: String::new(),
            alchemy_rpc: String::new(),
            public_rpc: String::new(),
            hot_wallet_key: String::new(),
            hot_wallet_keys: Vec::new(),
            swapper_v4: addr(4),
            swapper_v4s: vec![addr(4)],
            pool_manager: addr(5),
            liquidity_launcher: addr(6),
            instant_strategy: addr(7),
            server_bind: "127.0.0.1:0".to_owned(),
            admin_token: String::new(),
        };
        let unrelated_v4_init = FeedTx {
            tx_hash: B256::from([1; 32]),
            from: addr(1),
            to: Some(cfg.pool_manager),
            input: alloy::primitives::Bytes::from(vec![0xde, 0xad, 0xbe, 0xef]),
            value: alloy::primitives::U256::ZERO,
        };

        assert!(!rpc_candidate_looks_like_instant(&unrelated_v4_init, &cfg));
    }

    fn test_cfg() -> Config {
        Config {
            database_url: "sqlite://unused.db".to_owned(),
            sequencer_feed_ws: String::new(),
            alchemy_ws: String::new(),
            alchemy_rpc: String::new(),
            public_rpc: String::new(),
            hot_wallet_key: String::new(),
            hot_wallet_keys: Vec::new(),
            swapper_v4: addr(4),
            swapper_v4s: vec![addr(4)],
            pool_manager: addr(5),
            liquidity_launcher: addr(6),
            instant_strategy: addr(7),
            server_bind: "127.0.0.1:0".to_owned(),
            admin_token: String::new(),
        }
    }

    #[tokio::test]
    async fn process_feed_tx_reenables_disabled_drip_sender() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_hubs().await.unwrap();
        let to = addr(11);
        let stale_at = chrono::Utc::now() - chrono::Duration::hours(49);
        store
            .upsert_sender(&SenderConfig {
                address: to,
                enabled: false,
                buy_weth: 0.05,
                gas_gwei: None,
                mode: ExitMode::Hybrid,
                exit: default_exit_profile(),
                source: SenderSource::Drip,
                drip_from: Some(crate::detect::spinner()),
                drip_eth: Some(8.0),
                last_event: Some("drip · 8.00 ETH".to_owned()),
                armed_at: None,
            })
            .await
            .unwrap();
        store.set_sender_armed_at(to, stale_at).await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        process_feed_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &out_tx,
            FeedTx {
                tx_hash: B256::from([11; 32]),
                from: crate::detect::spinner(),
                to: Some(to),
                input: Bytes::new(),
                value: U256::from(9_000_000_000_000_000_000u128),
            },
        )
        .await
        .unwrap();

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                runtime.reload_from_store(&store).await.unwrap();
                if runtime.snapshot().senders.get(&to).is_some_and(|sender| sender.enabled) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("disabled drip sender should be re-enabled");

        assert_eq!(store.disable_stale_drip_senders(chrono::Utc::now()).await.unwrap(), 0);
    }
}
