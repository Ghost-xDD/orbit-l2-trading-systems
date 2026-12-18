use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use anyhow::{bail, Context, Result};
use axum::serve;
use chrono::Utc;
use desk_hopper::api::{self, ApiState};
use desk_hopper::backfill::{
    display_backfill_error, feed_txs_from_alchemy_json, fetch_alchemy_transfers, resume_smash_chain,
};
use desk_hopper::config::Config;
use desk_hopper::detect::{
    is_never_arm, parse_relay_requests, relay_dests_for_user, relay_requests_url,
    rpc_fallback_resume_cursor, rpc_fallback_should_crawl, AttemptDedup, DumpTracker,
};
use desk_hopper::entry::{handle_add, handle_dump, handle_launch, handle_v2_watch, TradeContext};
use desk_hopper::exec::{WalletPool, WalletSlot};
use desk_hopper::feed::{run_feed_forever, FeedTx};
use desk_hopper::nonce::NonceManager;
use desk_hopper::position::recover_open_positions;
use desk_hopper::runtime::RuntimeState;
use desk_hopper::store::{persist_candidate_after_promote, persist_smash_event, Store};
use desk_hopper::types::{DetectSource, ExitMode, HopperConfig, HopperSource};
use desk_hopper::wallet::{cheap_http, cheap_rpc_url};
use desk_hopper::watcher::{
    apply_created_helper, apply_relay_arms, apply_relay_intents, build_feed_filter, filter_rpc_txs,
    handle_feed_tx_observed, WatchEvent, WatcherConfig,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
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
    observed_at: Instant,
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

    if !boot.cfg.alchemy_rpc.trim().is_empty() {
        if let Err(error) =
            backfill_smashes(&boot.cfg.alchemy_rpc, &boot.runtime, &boot.store).await
        {
            tracing::warn!(
                error = %display_backfill_error(&error),
                "alchemy smash backfill failed"
            );
        }
    }

    let (feed_tx, mut feed_rx) = mpsc::channel::<FeedTx>(FEED_QUEUE_CAPACITY);
    let (observed_tx, observed_rx) = mpsc::channel::<ObservedTx>(FEED_QUEUE_CAPACITY);
    let (event_tx, event_rx) = mpsc::channel::<WatchEvent>(EVENT_QUEUE_CAPACITY);

    let watcher_cfg = watcher_config(&boot.cfg);

    let observed_sender = observed_tx.clone();
    tokio::spawn(async move {
        while let Some(tx) = feed_rx.recv().await {
            if observed_sender
                .send(ObservedTx {
                    tx,
                    source: DetectSource::Feed,
                    observed_at: Instant::now(),
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });

    if !boot.cfg.sequencer_feed_ws.trim().is_empty() {
        let filter = build_feed_filter(&boot.runtime, &watcher_cfg);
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
        watcher_cfg,
        observed_tx,
    ));

    tokio::spawn(classify_feed_forever(
        observed_rx,
        boot.runtime.clone(),
        watcher_cfg,
        event_tx,
    ));

    let entry_handle = tokio::spawn(run_event_worker(
        event_rx,
        boot.trade_ctx.clone(),
        (*boot.cfg).clone(),
    ));
    let shuttle_handle = tokio::spawn(run_relay_shuttle_poll(
        (*boot.cfg).clone(),
        boot.runtime.clone(),
        boot.store.clone(),
        boot.trade_ctx.clone(),
    ));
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
        result = shuttle_handle => result.context("join relay shuttle poll")??,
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
    seed_pointers_if_missing(&store, &cfg)
        .await
        .context("seed pointers")?;
    let runtime = RuntimeState::load_from_store(&store)
        .await
        .context("load runtime state from store")?;
    force_boot_disarmed(&store, &runtime)
        .await
        .context("force boot disarmed")?;

    ensure_live_config(&cfg)?;
    let cheap = cheap_rpc_url(&cfg)?.to_owned();
    let exec = desk_hopper::wallet::exec_rpc_url(&cfg)?.to_owned();
    let pool = Arc::new(
        WalletPool::from_keys(&cfg.hot_wallet_keys, &cheap, &exec)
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

async fn seed_pointers_if_missing(store: &Store, cfg: &Config) -> Result<()> {
    if store.load_pointers().await?.is_some() {
        return Ok(());
    }
    store
        .save_pointers(&desk_hopper::detect::PointerState {
            treasury: cfg.desk_treasury,
            operator: cfg.desk_operator,
            helper: cfg.desk_helper,
            candidate: None,
        })
        .await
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

fn watcher_config(cfg: &Config) -> WatcherConfig {
    WatcherConfig {
        liquidity_launcher: cfg.liquidity_launcher,
        instant_strategy: cfg.instant_strategy,
        pons_v1_factory: cfg.pons_v1_factory,
        pons_v2_factory: cfg.pons_v2_factory,
        universal_router: cfg.universal_router,
        lifi_diamond: cfg.lifi_diamond,
        permit2_proxy: cfg.lifi_permit2_proxy,
        relay_depository: cfg.relay_depository,
        f70d: cfg.f70d,
        multicall3: cfg.multicall3,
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

async fn backfill_smashes(rpc: &str, runtime: &RuntimeState, store: &Store) -> Result<()> {
    let start = runtime.snapshot().pointers.clone();
    let mut pages: HashMap<Address, Vec<FeedTx>> = HashMap::new();

    async fn ensure_page(
        rpc: &str,
        pages: &mut HashMap<Address, Vec<FeedTx>>,
        from: Address,
    ) -> Result<()> {
        if from.is_zero() || pages.contains_key(&from) {
            return Ok(());
        }
        let json = fetch_alchemy_transfers(rpc, from).await?;
        let txs = feed_txs_from_alchemy_json(&json);
        pages.insert(from, txs);
        Ok(())
    }

    if start.candidate.is_none() {
        ensure_page(rpc, &mut pages, start.treasury).await?;
        ensure_page(rpc, &mut pages, start.operator).await?;
    }

    let mut walk_pages_fetched = 0usize;
    let pointers = 'walk: loop {
        let pointers = resume_smash_chain(start.clone(), &pages, 8);

        let Some(candidate) = pointers.candidate.clone() else {
            break 'walk pointers;
        };
        if candidate.addr.is_zero() {
            break 'walk pointers;
        }
        if pages.contains_key(&candidate.addr) {
            break 'walk pointers;
        }
        if walk_pages_fetched >= 8 {
            break 'walk pointers;
        }
        ensure_page(rpc, &mut pages, candidate.addr).await?;
        walk_pages_fetched += 1;
    };

    match pointers.candidate.clone() {
        Some(candidate) => {
            runtime.set_candidate(candidate.clone());
            store.save_smash_candidate(Some(&candidate)).await?;
            let watermark = candidate.at_unix.max(Utc::now().timestamp());
            store.set_smash_watermark(watermark).await?;
        }
        None => {
            store.save_smash_candidate(None).await?;
            store.set_smash_watermark(Utc::now().timestamp()).await?;
        }
    }
    Ok(())
}

async fn classify_feed_forever(
    mut observed_rx: mpsc::Receiver<ObservedTx>,
    runtime: RuntimeState,
    watcher_cfg: WatcherConfig,
    event_tx: mpsc::Sender<WatchEvent>,
) {
    let mut dump = DumpTracker::new(runtime.snapshot().defaults.dump_threshold);
    while let Some(observed) = observed_rx.recv().await {
        dump.set_threshold(runtime.snapshot().defaults.dump_threshold);
        for event in handle_feed_tx_observed(
            &observed.tx,
            &runtime,
            &mut dump,
            &watcher_cfg,
            observed.source,
            observed.observed_at,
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
    cfg: Config,
) -> Result<()> {
    while let Some(event) = event_rx.recv().await {
        match event {
            WatchEvent::Arm { addr, source } => {
                trade_ctx
                    .store
                    .append_event(source.as_str(), &format!("arm {}", addr))
                    .await?;
                persist_armed_hopper(addr, source, &trade_ctx).await?;
            }
            WatchEvent::Smash(candidate) => {
                trade_ctx
                    .store
                    .append_event(
                        "smash",
                        &format!("candidate={} wei={}", candidate.addr, candidate.wei),
                    )
                    .await?;
                persist_smash_event(&trade_ctx.store, &candidate).await?;
            }
            WatchEvent::PromotePointer { role, addr } => {
                persist_helper_promote(&trade_ctx, role, addr).await?;
            }
            WatchEvent::HelperCreate { tx_hash } => {
                if let Err(error) = resolve_helper_create(tx_hash, &trade_ctx, &cfg).await {
                    tracing::warn!(%error, %tx_hash, "helper create receipt failed");
                }
            }
            WatchEvent::Launch(signal) => {
                if let Err(error) = handle_launch(signal, trade_ctx.clone()).await {
                    let error = display_backfill_error(&error);
                    trade_ctx
                        .store
                        .append_event("fail", &format!("launch failed: {error}"))
                        .await?;
                    tracing::warn!(%error, "handle_launch failed");
                }
            }
            WatchEvent::V2Watch { hopper, tx_hash } => {
                handle_v2_watch(&trade_ctx.store, hopper, tx_hash).await?;
            }
            WatchEvent::Dump(burst) => {
                trade_ctx
                    .store
                    .append_event(
                        "dump",
                        &format!("token={} froms={}", burst.token, burst.froms.len()),
                    )
                    .await?;
                handle_dump(&burst, &trade_ctx).await?;
            }
            WatchEvent::Add {
                shooter,
                token,
                timestamp,
            } => {
                trade_ctx
                    .store
                    .append_event("add", &format!("shooter={shooter} token={token}"))
                    .await?;
                if let Err(error) = handle_add(token, timestamp, trade_ctx.clone()).await {
                    let error = display_backfill_error(&error);
                    trade_ctx
                        .store
                        .append_event("fail", &format!("add failed: {error}"))
                        .await?;
                    tracing::warn!(%error, "handle_add failed");
                }
            }
            WatchEvent::StealthPending => {
                trade_ctx
                    .store
                    .append_event("stealth_pending", "operator/treasury dest unpublished")
                    .await?;
            }
            WatchEvent::RelayLookup { hash } => {
                if let Err(error) = handle_relay_lookup(hash, &trade_ctx, &cfg).await {
                    tracing::warn!(?error, %hash, "relay hash lookup failed");
                }
            }
            WatchEvent::BundleConfirm { hopper, wei } => {
                trade_ctx
                    .store
                    .append_event("bundle_confirm", &format!("hopper={hopper} wei={wei}"))
                    .await?;
            }
        }
    }
    Ok(())
}

async fn persist_helper_promote(
    trade_ctx: &TradeContext,
    role: desk_hopper::types::PointerRole,
    addr: Address,
) -> Result<()> {
    trade_ctx.store.upsert_pointer(role, addr).await?;
    persist_candidate_after_promote(&trade_ctx.store, &trade_ctx.runtime).await?;
    if role == desk_hopper::types::PointerRole::Helper {
        trade_ctx.runtime.force_drop_hopper(addr);
        trade_ctx.store.delete_hopper(addr).await?;
    }
    trade_ctx
        .store
        .append_event(role.as_str(), &format!("promote {addr}"))
        .await?;
    Ok(())
}

async fn resolve_helper_create(tx_hash: B256, ctx: &TradeContext, cfg: &Config) -> Result<()> {
    const ATTEMPTS: usize = 8;
    const DELAY_MS: u64 = 250;
    let url = cheap_rpc_url(cfg)?;
    let provider = cheap_http(url)?;
    let mut receipt = None;
    for attempt in 0..ATTEMPTS {
        if let Some(found) = provider.get_transaction_receipt(tx_hash).await? {
            receipt = Some(found);
            break;
        }
        if attempt + 1 < ATTEMPTS {
            tokio::time::sleep(tokio::time::Duration::from_millis(DELAY_MS)).await;
        }
    }
    let Some(receipt) = receipt else {
        return Ok(());
    };
    let Some(created) = receipt.contract_address else {
        return Ok(());
    };
    if is_never_arm(created) {
        return Ok(());
    }
    if ctx.runtime.snapshot().pointers.helper == Some(created) {
        return Ok(());
    }
    let event = apply_created_helper(&ctx.runtime, created);
    if let WatchEvent::PromotePointer { role, addr } = event {
        persist_helper_promote(ctx, role, addr).await?;
    }
    Ok(())
}

async fn handle_relay_lookup(hash: B256, ctx: &TradeContext, cfg: &Config) -> Result<()> {
    let query = format!("hash={hash:#x}");
    let json = fetch_relay_json(&cfg.relay_api_url, &cfg.relay_api_key, &query).await?;
    let intents = parse_relay_requests(&json);
    let unix = Utc::now().timestamp();
    for event in apply_relay_intents(&ctx.runtime, &intents, unix) {
        if let WatchEvent::Arm { addr, source } = event {
            persist_armed_hopper(addr, source, ctx).await?;
        }
    }
    Ok(())
}

async fn fetch_relay_json(base: &str, api_key: &str, query: &str) -> Result<Value> {
    let url = relay_requests_url(base, !api_key.is_empty(), query);
    let client = alloy::transports::http::reqwest::Client::new();
    let mut req = client.get(&url);
    if !api_key.is_empty() {
        req = req.header("x-api-key", api_key);
    }
    let text = req
        .send()
        .await
        .context("relay http")?
        .text()
        .await
        .context("relay body")?;
    serde_json::from_str(&text).context("relay json")
}

async fn persist_armed_hopper(
    addr: Address,
    source: HopperSource,
    ctx: &TradeContext,
) -> Result<()> {
    let snapshot = ctx.runtime.snapshot();
    let defaults = snapshot.defaults.clone();
    let now = Utc::now().timestamp();
    let existing = snapshot.hoppers.get(&addr).cloned();
    let hopper = existing.unwrap_or(HopperConfig {
        address: addr,
        enabled: true,
        buy_weth: defaults.buy_weth,
        gas_gwei: None,
        mode: ExitMode::Hybrid,
        exit: defaults.exit.clone(),
        source,
        last_seen_unix: now,
        last_launch: None,
    });
    let hopper = HopperConfig {
        last_seen_unix: now,
        source,
        ..hopper
    };
    ctx.store.upsert_hopper(&hopper).await?;
    ctx.runtime.upsert_hopper(hopper);
    Ok(())
}

async fn run_relay_shuttle_poll(
    cfg: Config,
    runtime: RuntimeState,
    store: Store,
    ctx: TradeContext,
) -> Result<()> {
    let interval = Duration::from_secs(cfg.relay_poll_secs.max(1));
    let mut ticker = time::interval(interval);
    loop {
        ticker.tick().await;
        let snap = runtime.snapshot();
        let shuttles: Vec<Address> = snap.relay_shuttles.iter().copied().collect();
        drop(snap);
        for shuttle in shuttles {
            let query = format!("user={shuttle:#x}");
            let json = match fetch_relay_json(&cfg.relay_api_url, &cfg.relay_api_key, &query).await
            {
                Ok(json) => json,
                Err(error) => {
                    tracing::debug!(?error, %shuttle, "relay user poll failed");
                    continue;
                }
            };
            let intents = parse_relay_requests(&json);
            let dests = relay_dests_for_user(&intents, shuttle);
            let unix = Utc::now().timestamp();
            for event in apply_relay_arms(&runtime, &dests, unix) {
                if let WatchEvent::Arm { addr, source } = event {
                    if let Err(error) = persist_armed_hopper(addr, source, &ctx).await {
                        tracing::warn!(?error, %addr, "persist shuttle hopper failed");
                    }
                    let _ = store
                        .append_event("relay", &format!("shuttle={shuttle} arm={addr}"))
                        .await;
                }
            }
        }
    }
}

async fn run_rpc_fallback_forever(
    cfg: Config,
    runtime: RuntimeState,
    watcher_cfg: WatcherConfig,
    observed_tx: mpsc::Sender<ObservedTx>,
) {
    let mut failures = 0u32;
    loop {
        match run_rpc_fallback(&cfg, &runtime, &watcher_cfg, &observed_tx).await {
            Ok(()) => failures = 0,
            Err(_) => {
                let delay = rpc_retry_delay(failures);
                failures = failures.saturating_add(1);
                tracing::warn!(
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
    watcher_cfg: &WatcherConfig,
    observed_tx: &mpsc::Sender<ObservedTx>,
) -> Result<()> {
    let rpc = cheap_rpc_url(cfg)?.to_owned();
    let provider = cheap_http(&rpc)?;
    let mut ever_healthy = false;
    let mut unhealthy_since: Option<Instant> = None;
    let mut cursor_armed = false;
    let mut cursor = 0u64;
    loop {
        time::sleep(RPC_POLL_INTERVAL).await;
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
            match provider.get_block_number().await {
                Ok(latest) => {
                    cursor = rpc_fallback_resume_cursor(latest, RPC_BACKFILL_BLOCKS);
                    cursor_armed = true;
                }
                Err(_) => {
                    tracing::debug!("rpc fallback head failed");
                    continue;
                }
            }
        }
        let latest = match provider.get_block_number().await {
            Ok(n) => n,
            Err(_) => {
                tracing::debug!("rpc fallback head failed");
                continue;
            }
        };
        while cursor <= latest {
            let block = match provider.get_block_by_number(cursor.into(), true).await {
                Ok(block) => block,
                Err(_) => {
                    tracing::debug!(block = cursor, "rpc fallback block fetch failed");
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
                for tx in filter_rpc_txs(txs, watcher_cfg, runtime) {
                    if observed_tx
                        .send(ObservedTx {
                            tx,
                            source: DetectSource::Rpc,
                            observed_at: Instant::now(),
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
    use desk_hopper::config::Config;
    use desk_hopper::detect::AttemptDedup;
    use desk_hopper::exec::{ExecSendLock, WalletPool, WalletSlot};
    use desk_hopper::nonce::NonceManager;
    use desk_hopper::types::GlobalDefaults;
    use desk_hopper::wallet::HotWallet;

    fn test_config() -> Config {
        Config {
            database_url: "sqlite://test.db".to_owned(),
            sequencer_feed_ws: String::new(),
            alchemy_ws: String::new(),
            alchemy_rpc: "http://localhost:8545".to_owned(),
            alchemy_exec: String::new(),
            public_rpc: String::new(),
            sequencer_rpc: String::new(),
            hot_wallet_keys: vec!["0x01".repeat(32)],
            swapper_v4: Address::ZERO,
            pool_manager: Address::from([1; 20]),
            liquidity_launcher: Address::from([2; 20]),
            instant_strategy: Address::from([3; 20]),
            multicall3: Address::from([4; 20]),
            universal_router: Address::from([5; 20]),
            permit2: Address::from([6; 20]),
            lifi_diamond: Address::from([7; 20]),
            lifi_permit2_proxy: Address::from([8; 20]),
            relay_depository: Address::from([9; 20]),
            f70d: Address::from([10; 20]),
            pons_v1_factory: Address::from([11; 20]),
            pons_v2_factory: Address::from([12; 20]),
            pons_v2_launch_deployer: Address::from([13; 20]),
            router: Address::from([14; 20]),
            weth: Address::from([15; 20]),
            v3_factory: Address::from([16; 20]),
            desk_treasury: Address::from([17; 20]),
            desk_operator: Address::from([18; 20]),
            desk_helper: Some(Address::from([19; 20])),
            server_bind: "127.0.0.1:8083".to_owned(),
            admin_token: String::new(),
            relay_api_url: "https://api.relay.link".to_owned(),
            relay_api_key: String::new(),
            relay_poll_secs: 2,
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
            .save_globals(&desk_hopper::store::StoredGlobals {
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
        runtime.arm_now(keep, HopperSource::Native, 1_700_000_000);
        let ctx = test_trade_ctx(store.clone(), runtime.clone()).await;

        persist_armed_hopper(persisted, HopperSource::Native, &ctx)
            .await
            .unwrap();

        let snap = runtime.snapshot();
        assert!(snap
            .hot_set
            .is_hot(keep, 1_700_000_000, snap.defaults.ttl_secs));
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
