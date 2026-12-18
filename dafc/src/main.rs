use alloy::primitives::{Address, B256};
use alloy::providers::{Provider, ProviderBuilder};
use anyhow::{bail, Context, Result};
use axum::serve;
use chrono::Utc;
use dafc_hopper::api::{self, ApiState};
use dafc_hopper::base;
use dafc_hopper::config::Config;
use dafc_hopper::detect::{AttemptDedup, FadeTracker};
use dafc_hopper::entry::{handle_fade, handle_launch, handle_v2_watch, TradeContext};
use dafc_hopper::exec::{WalletPool, WalletSlot};
use dafc_hopper::feed::{run_feed_forever, FeedTx};
use dafc_hopper::nonce::NonceManager;
use dafc_hopper::position::recover_open_positions;
use dafc_hopper::runtime::RuntimeState;
use dafc_hopper::store::Store;
use dafc_hopper::types::{DetectSource, ExitMode, HopperConfig, HopperSource};
use dafc_hopper::watcher::{
    build_feed_filter, filter_rpc_txs, handle_feed_tx, WatchEvent, WatcherConfig,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{self, Duration};

const FEED_QUEUE_CAPACITY: usize = 512;
const EVENT_QUEUE_CAPACITY: usize = 512;
const DAY_ROLLOVER_INTERVAL: Duration = Duration::from_secs(60);
const RPC_POLL_INTERVAL: Duration = Duration::from_millis(800);
const RPC_BACKFILL_BLOCKS: u64 = 3;

fn rpc_retry_delay(attempt: u32) -> Duration {
    let secs = 1u64.checked_shl(attempt).unwrap_or(u64::MAX).min(30);
    Duration::from_secs(secs)
}

struct BootResources {
    cfg: Arc<Config>,
    store: Store,
    runtime: RuntimeState,
    trade_ctx: TradeContext,
    pool: Arc<WalletPool>,
}

#[derive(Debug, Clone)]
struct ObservedTx {
    tx: FeedTx,
    source: DetectSource,
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    run().await
}

async fn run() -> Result<()> {
    let boot = boot_from_env().await?;
    restore_pending_exit_nonce(&boot.store, boot.trade_ctx.nonce.as_ref())
        .await
        .context("restore pending exit nonce guard")?;
    recover_open_positions(boot.trade_ctx.clone())
        .await
        .context("recover open positions")?;

    let (feed_tx, mut feed_rx) = mpsc::channel::<FeedTx>(FEED_QUEUE_CAPACITY);
    let (observed_tx, observed_rx) = mpsc::channel::<ObservedTx>(FEED_QUEUE_CAPACITY);
    let (event_tx, event_rx) = mpsc::channel::<WatchEvent>(EVENT_QUEUE_CAPACITY);

    let watcher_cfg = WatcherConfig {
        dafc: boot.cfg.dafc,
        pons_v1_factory: boot.cfg.pons_v1_factory,
        pons_v2_factory: boot.cfg.pons_v2_factory,
        liquidity_launcher: boot.cfg.liquidity_launcher,
        instant_strategy: boot.cfg.instant_strategy,
    };

    let observed_sender = observed_tx.clone();
    tokio::spawn(async move {
        while let Some(tx) = feed_rx.recv().await {
            if observed_sender
                .send(ObservedTx {
                    tx,
                    source: DetectSource::Feed,
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });

    if !boot.cfg.sequencer_feed_ws.trim().is_empty() {
        let filter = build_feed_filter(
            &boot.runtime,
            boot.cfg.dafc,
            boot.cfg.pons_v1_factory,
            boot.cfg.pons_v2_factory,
        );
        tokio::spawn(run_feed_forever(
            boot.cfg.sequencer_feed_ws.clone(),
            filter,
            feed_tx,
            boot.runtime.clone(),
        ));
    } else {
        tracing::warn!("SEQUENCER_FEED_WS unset; relying on RPC fallback only");
    }

    tokio::spawn(run_rpc_fallback_forever(
        (*boot.cfg).clone(),
        boot.runtime.clone(),
        observed_tx,
    ));

    tokio::spawn(base::run_base_arm_forever(
        (*boot.cfg).clone(),
        boot.runtime.clone(),
        boot.store.clone(),
    ));

    tokio::spawn(classify_feed_forever(
        observed_rx,
        boot.runtime.clone(),
        watcher_cfg,
        event_tx,
    ));

    let entry_handle = tokio::spawn(run_event_worker(event_rx, boot.trade_ctx.clone()));

    let api_bind = boot.cfg.server_bind.clone();
    let api_state = ApiState::new(
        boot.store.clone(),
        boot.runtime.clone(),
        boot.cfg.admin_token.clone(),
    )
    .with_wallet_pool(Arc::clone(&boot.pool))
    .with_fund_targets(boot.cfg.weth, boot.cfg.swapper_v4);
    let api_handle = tokio::spawn(run_api_server(api_bind, api_state));
    let rollover_handle = tokio::spawn(run_day_rollover(boot.store.clone()));

    tokio::select! {
        result = entry_handle => result.context("join event worker")??,
        result = api_handle => result.context("join api server")??,
        result = rollover_handle => result.context("join day rollover ticker")??,
        signal = tokio::signal::ctrl_c() => signal.context("wait for ctrl-c")?,
    }

    Ok(())
}

async fn boot_from_env() -> Result<BootResources> {
    boot_from_config(Config::from_env().context("load env config")?).await
}

async fn boot_from_config(cfg: Config) -> Result<BootResources> {
    let store = Store::connect(&cfg.database_url)
        .await
        .context("connect store + migrate")?;
    let runtime = RuntimeState::load_from_store(&store)
        .await
        .context("load runtime state from store")?;
    force_boot_disarmed(&store, &runtime)
        .await
        .context("force boot disarmed")?;

    ensure_live_config(&cfg)?;
    let pool = Arc::new(
        WalletPool::from_keys(&cfg.hot_wallet_keys, wallet_rpc_url(&cfg)?)
            .await
            .context("build wallet pool")?,
    );
    let first: &WalletSlot = pool.first();
    let trade_ctx = TradeContext::new(
        Arc::new(cfg.clone()),
        runtime.clone(),
        store.clone(),
        Arc::clone(&first.wallet),
        Arc::clone(&first.nonce),
        first.send_lock.clone(),
        Arc::clone(&pool),
        Arc::new(AttemptDedup::new()),
    );

    Ok(BootResources {
        cfg: Arc::new(cfg),
        store,
        runtime,
        trade_ctx,
        pool,
    })
}

async fn force_boot_disarmed(store: &Store, runtime: &RuntimeState) -> Result<()> {
    store.set_armed(false).await?;
    runtime.set_armed(false);
    Ok(())
}

fn ensure_live_config(cfg: &Config) -> Result<()> {
    if cfg.hot_wallet_keys.is_empty() {
        bail!("live mode requires HOT_WALLET_KEYS or HOT_WALLET_KEY");
    }
    Ok(())
}

fn wallet_rpc_url(cfg: &Config) -> Result<&str> {
    if !cfg.alchemy_rpc.trim().is_empty() {
        Ok(cfg.alchemy_rpc.as_str())
    } else if !cfg.public_rpc.trim().is_empty() {
        Ok(cfg.public_rpc.as_str())
    } else {
        bail!("live mode requires ALCHEMY_RPC or PUBLIC_RPC")
    }
}

async fn restore_pending_exit_nonce(store: &Store, nonce: &NonceManager) -> Result<()> {
    for position in store.list_open_positions().await? {
        let Some(pending) = position.pending_exit else {
            continue;
        };
        let Some(pending_nonce) = pending.nonce else {
            continue;
        };
        let tx_hash = pending
            .tx_hash
            .as_deref()
            .map(str::parse::<B256>)
            .transpose()
            .context("parse persisted pending exit tx hash")?;
        nonce.mark_stuck(pending_nonce, tx_hash, true);
        break;
    }
    Ok(())
}

async fn classify_feed_forever(
    mut observed_rx: mpsc::Receiver<ObservedTx>,
    runtime: RuntimeState,
    watcher_cfg: WatcherConfig,
    event_tx: mpsc::Sender<WatchEvent>,
) {
    let defaults = runtime.snapshot().defaults.clone();
    let mut fade = FadeTracker::new(defaults.fade_threshold, defaults.fade_cooldown_secs);
    let mut last_burst = None;
    while let Some(observed) = observed_rx.recv().await {
        let live_defaults = runtime.snapshot().defaults.clone();
        fade.update_params(
            live_defaults.fade_threshold,
            live_defaults.fade_cooldown_secs,
        );
        for event in handle_feed_tx(
            &observed.tx,
            &runtime,
            &mut fade,
            &mut last_burst,
            &watcher_cfg,
            observed.source,
        ) {
            if event_tx.send(event).await.is_err() {
                return;
            }
        }
    }
}

async fn run_event_worker(
    mut event_rx: mpsc::Receiver<WatchEvent>,
    trade_ctx: TradeContext,
) -> Result<()> {
    let mut fade_blocked_until: HashMap<Address, i64> = HashMap::new();
    while let Some(event) = event_rx.recv().await {
        let now = Utc::now().timestamp();
        fade_blocked_until.retain(|_, until| *until >= now);
        match event {
            WatchEvent::Arm { addr, reason } => {
                trade_ctx
                    .store
                    .append_event(reason, &format!("arm {}", addr))
                    .await?;
                persist_armed_hopper(addr, &trade_ctx, "rh").await?;
            }
            WatchEvent::Fade(burst) => {
                trade_ctx
                    .store
                    .append_event(
                        "fade",
                        &format!(
                            "fade burst={} until={}",
                            burst.sweepers.len(),
                            burst.until_unix
                        ),
                    )
                    .await?;
                for hopper in &burst.sweepers {
                    fade_blocked_until.insert(*hopper, burst.until_unix);
                }
                handle_fade(&burst, &trade_ctx).await?;
            }
            WatchEvent::Launch(signal) => {
                if fade_blocked_until
                    .get(&signal.hopper)
                    .is_some_and(|until| *until >= now)
                {
                    trade_ctx
                        .store
                        .append_event(
                            "skip",
                            &format!(
                                "skip hopper={} venue={} fade-blocked",
                                signal.hopper,
                                signal.venue.as_str()
                            ),
                        )
                        .await?;
                    tracing::info!(hopper = %signal.hopper, "skip launch while fade-blocked");
                    continue;
                }
                if let Err(error) = handle_launch(signal, trade_ctx.clone()).await {
                    trade_ctx
                        .store
                        .append_event("fail", &format!("launch failed: {error}"))
                        .await?;
                    tracing::warn!(?error, "handle_launch failed");
                }
            }
            WatchEvent::V2Watch { hopper, tx_hash } => {
                handle_v2_watch(&trade_ctx.store, hopper, tx_hash).await?;
            }
        }
    }
    Ok(())
}

async fn persist_armed_hopper(addr: Address, ctx: &TradeContext, chain: &str) -> Result<()> {
    let snapshot = ctx.runtime.snapshot();
    let defaults = snapshot.defaults.clone();
    let now = Utc::now().timestamp();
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
        chain: chain.to_owned(),
    });
    ctx.store
        .upsert_hopper(&HopperConfig {
            last_seen_unix: now,
            chain: chain.to_owned(),
            ..hopper
        })
        .await?;
    Ok(())
}

async fn run_rpc_fallback_forever(
    cfg: Config,
    runtime: RuntimeState,
    observed_tx: mpsc::Sender<ObservedTx>,
) {
    let mut failures = 0u32;
    loop {
        match run_rpc_fallback(&cfg, &runtime, &observed_tx).await {
            Ok(()) => failures = 0,
            Err(error) => {
                let delay = rpc_retry_delay(failures);
                failures = failures.saturating_add(1);
                tracing::warn!(
                    ?error,
                    delay_secs = delay.as_secs(),
                    "rpc fallback failed; retrying"
                );
                time::sleep(delay).await;
            }
        }
    }
}

async fn run_rpc_fallback(
    cfg: &Config,
    runtime: &RuntimeState,
    observed_tx: &mpsc::Sender<ObservedTx>,
) -> Result<()> {
    let rpc = wallet_rpc_url(cfg)?.to_owned();
    let provider = ProviderBuilder::new().on_http(rpc.parse().context("parse fallback rpc")?);
    let mut cursor = provider
        .get_block_number()
        .await?
        .saturating_sub(RPC_BACKFILL_BLOCKS);
    loop {
        time::sleep(RPC_POLL_INTERVAL).await;
        let latest = match provider.get_block_number().await {
            Ok(n) => n,
            Err(error) => {
                tracing::debug!(?error, "rpc fallback head failed");
                continue;
            }
        };
        while cursor <= latest {
            let block = match provider.get_block_by_number(cursor.into(), true).await {
                Ok(block) => block,
                Err(error) => {
                    tracing::debug!(?error, block = cursor, "rpc fallback block fetch failed");
                    break;
                }
            };
            if let Some(block) = block {
                let txs = block
                    .transactions
                    .into_transactions()
                    .into_iter()
                    .map(|tx| FeedTx {
                        tx_hash: tx.hash,
                        from: tx.from,
                        to: tx.to,
                        input: tx.input.clone(),
                        value: tx.value,
                        timestamp: None,
                    })
                    .collect::<Vec<_>>();
                for tx in filter_rpc_txs(
                    txs,
                    cfg.dafc,
                    cfg.pons_v1_factory,
                    cfg.pons_v2_factory,
                    runtime,
                ) {
                    if observed_tx
                        .send(ObservedTx {
                            tx,
                            source: DetectSource::Rpc,
                        })
                        .await
                        .is_err()
                    {
                        return Ok(());
                    }
                }
            }
            cursor = cursor.saturating_add(1);
        }
    }
}

async fn run_api_server(bind: String, state: ApiState) -> Result<()> {
    let listener = TcpListener::bind(&bind)
        .await
        .with_context(|| format!("bind api server on {bind}"))?;
    tracing::info!(bind = %bind, "api server listening");
    serve(listener, api::router(state))
        .await
        .context("serve api router")
}

async fn run_day_rollover(store: Store) -> Result<()> {
    store
        .roll_day_if_needed()
        .await
        .context("roll day on startup")?;
    let mut ticker = time::interval(DAY_ROLLOVER_INTERVAL);
    loop {
        ticker.tick().await;
        store
            .roll_day_if_needed()
            .await
            .context("roll day on ticker")?;
    }
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,sqlx=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use dafc_hopper::config::Config;
    use dafc_hopper::exec::{ExecSendLock, WalletPool, WalletSlot};
    use dafc_hopper::nonce::NonceManager;
    use dafc_hopper::types::{GlobalDefaults, HopperSource};
    use dafc_hopper::wallet::HotWallet;

    fn test_config() -> Config {
        Config {
            database_url: "sqlite://test.db".to_owned(),
            sequencer_feed_ws: String::new(),
            alchemy_ws: String::new(),
            alchemy_rpc: "http://localhost:8545".to_owned(),
            public_rpc: String::new(),
            base_rpc: "http://localhost:8545".to_owned(),
            hot_wallet_keys: vec!["0x01".repeat(32)],
            swapper_v4: Address::ZERO,
            pool_manager: Address::from([1; 20]),
            liquidity_launcher: Address::from([2; 20]),
            instant_strategy: Address::from([3; 20]),
            dafc: Address::from([4; 20]),
            distributor_base: Address::from([5; 20]),
            pons_v1_factory: Address::from([6; 20]),
            pons_v2_factory: Address::from([7; 20]),
            router: Address::from([8; 20]),
            weth: Address::from([9; 20]),
            v3_factory: Address::from([10; 20]),
            relay_depository: Address::from([11; 20]),
            server_bind: "127.0.0.1:0".to_owned(),
            admin_token: String::new(),
        }
    }

    fn test_wallet_slot() -> WalletSlot {
        let key = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
        WalletSlot {
            wallet: Arc::new(HotWallet::from_key("http://localhost:8545", key).unwrap()),
            nonce: Arc::new(NonceManager::seed_at(1)),
            send_lock: ExecSendLock::new(),
        }
    }

    async fn test_trade_ctx(store: Store, runtime: RuntimeState) -> TradeContext {
        let pool = Arc::new(WalletPool::new_for_test(vec![test_wallet_slot()]).unwrap());
        let first = pool.first();
        TradeContext::new(
            Arc::new(test_config()),
            runtime,
            store,
            Arc::clone(&first.wallet),
            Arc::clone(&first.nonce),
            first.send_lock.clone(),
            pool,
            Arc::new(AttemptDedup::new()),
        )
    }

    #[tokio::test]
    async fn boot_force_disarmed_clears_persisted_armed_flag() {
        let store = Store::open_temp().await.unwrap();
        store
            .save_globals(&dafc_hopper::store::StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults::default(),
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!(runtime.snapshot().armed);

        force_boot_disarmed(&store, &runtime).await.unwrap();

        assert!(!runtime.snapshot().armed);
        assert!(!store.load_globals().await.unwrap().armed);
    }

    #[tokio::test]
    async fn persist_armed_hopper_does_not_wipe_live_hot_set() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let keep = Address::from([0xaa; 20]);
        let persisted = Address::from([0xbb; 20]);
        runtime.arm_now(keep, HopperSource::Rail, 1_700_000_000);
        let ctx = test_trade_ctx(store.clone(), runtime.clone()).await;

        persist_armed_hopper(persisted, &ctx, "rh").await.unwrap();

        let snap = runtime.snapshot();
        assert!(snap.hot.contains(&keep));
        assert!(store
            .list_hoppers()
            .await
            .unwrap()
            .iter()
            .any(|hopper| hopper.address == persisted));
    }

    #[test]
    fn rpc_retry_delay_grows_and_caps() {
        assert_eq!(rpc_retry_delay(0), Duration::from_secs(1));
        assert_eq!(rpc_retry_delay(1), Duration::from_secs(2));
        assert_eq!(rpc_retry_delay(5), Duration::from_secs(30));
        assert_eq!(rpc_retry_delay(10), Duration::from_secs(30));
    }
}
