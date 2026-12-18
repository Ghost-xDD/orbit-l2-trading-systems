use alloy::primitives::{Address, B256};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use instant_sniper::api::{self, ApiState};
use instant_sniper::config::Config;
use instant_sniper::entry::{handle_launch, TradeContext};
use instant_sniper::nonce::NonceManager;
use instant_sniper::position::recover_open_positions;
use instant_sniper::runtime::RuntimeState;
use instant_sniper::store::Store;
use instant_sniper::wallet::{align_swappers, WalletPool};
use instant_sniper::watcher::{run_watcher, LaunchEvent};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{self, Duration};

const LAUNCH_QUEUE_CAPACITY: usize = 256;
const DAY_ROLLOVER_INTERVAL: Duration = Duration::from_secs(60);
const STALE_DRIP_INTERVAL: Duration = Duration::from_secs(60);

struct BootResources {
    cfg: Arc<Config>,
    store: Store,
    runtime: RuntimeState,
    pool: Arc<WalletPool>,
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    run().await
}

async fn run() -> Result<()> {
    let boot = boot_from_env().await?;
    let watcher_cfg = (*boot.cfg).clone();
    let watcher_runtime = boot.runtime.clone();
    let watcher_store = boot.store.clone();
    let api_bind = boot.cfg.server_bind.clone();
    let api_state = ApiState::new(
        boot.store.clone(),
        boot.runtime.clone(),
        boot.cfg.admin_token.clone(),
    )
    .with_pool(Arc::clone(&boot.pool));
    let rollover_store = boot.store.clone();
    let stale_drip_store = boot.store.clone();
    let stale_drip_runtime = boot.runtime.clone();
    let trade_ctx = TradeContext::new(
        Arc::clone(&boot.cfg),
        boot.runtime.clone(),
        boot.store.clone(),
        Arc::clone(&boot.pool),
    );

    restore_pending_exit_nonces(&boot.store, boot.pool.as_ref())
        .await
        .context("restore pending exit nonce guard")?;
    recover_open_positions(trade_ctx.clone())
        .await
        .context("recover open positions")?;

    let (launch_tx, launch_rx) = mpsc::channel::<LaunchEvent>(LAUNCH_QUEUE_CAPACITY);
    let entry_handle = tokio::spawn(run_entry_worker(launch_rx, trade_ctx.clone()));
    let watcher_handle = tokio::spawn(async move {
        run_watcher(watcher_cfg, watcher_runtime, watcher_store, launch_tx).await;
        Ok::<(), anyhow::Error>(())
    });

    let api_handle = tokio::spawn(run_api_server(api_bind, api_state));

    let rollover_handle = tokio::spawn(run_day_rollover(rollover_store));
    let stale_drip_handle =
        tokio::spawn(run_stale_drip_ticker(stale_drip_store, stale_drip_runtime));

    tokio::select! {
        result = entry_handle => result.context("join entry worker")??,
        result = watcher_handle => result.context("join watcher")??,
        result = api_handle => result.context("join api server")??,
        result = rollover_handle => result.context("join day rollover ticker")??,
        _ = stale_drip_handle => {},
        signal = tokio::signal::ctrl_c() => signal.context("wait for ctrl-c")?,
    }

    Ok(())
}

async fn restore_pending_exit_nonces(store: &Store, pool: &WalletPool) -> Result<()> {
    restore_pending_exit_nonce_guards(store.list_open_positions().await?, |wallet_address| {
        pool.slot_for_position_wallet(wallet_address)
            .map(|slot| Arc::clone(&slot.nonce))
    })
}

fn restore_pending_exit_nonce_guards(
    positions: Vec<instant_sniper::store::PositionRecord>,
    mut nonce_for_wallet: impl FnMut(Option<Address>) -> Option<Arc<NonceManager>>,
) -> Result<()> {
    let mut restored = HashSet::new();
    for position in positions {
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
        let Some(nonce) = nonce_for_wallet(position.wallet_address) else {
            if let Some(addr) = position.wallet_address {
                tracing::warn!(
                    position_id = position.id,
                    %addr,
                    "skip pending exit nonce restore: wallet not in pool"
                );
            }
            continue;
        };
        if !restored.insert(Arc::as_ptr(&nonce)) {
            continue;
        }
        nonce.mark_stuck(pending_nonce, tx_hash, true);
    }
    Ok(())
}

async fn boot_from_env() -> Result<BootResources> {
    let cfg = Config::from_env().context("load env config")?;
    boot_from_config(cfg).await
}

async fn boot_from_config(cfg: Config) -> Result<BootResources> {
    let store = Store::connect(&cfg.database_url)
        .await
        .context("connect store + migrate")?;
    store.sync_desk_hubs().await.context("sync desk hubs")?;
    let runtime = RuntimeState::load_from_store(&store)
        .await
        .context("load runtime state from store")?;

    ensure_live_config(&cfg)?;
    wallet_rpc_url(&cfg)?;
    let pool = WalletPool::from_env(&cfg)
        .await
        .context("load wallet pool")?;
    let env_wallets: Vec<_> = pool
        .slots
        .iter()
        .map(|slot| (slot.wallet.address, slot.label.clone()))
        .collect();
    store
        .sync_wallets(&env_wallets)
        .await
        .context("sync wallets")?;
    for wallet in store.list_wallets().await.context("load wallets")? {
        pool.set_enabled(wallet.address, wallet.enabled);
    }

    Ok(BootResources {
        cfg: Arc::new(cfg),
        store,
        runtime,
        pool,
    })
}

fn ensure_live_config(cfg: &Config) -> Result<()> {
    if cfg.hot_wallet_keys.is_empty() || cfg.swapper_v4s.is_empty() {
        bail!("live mode requires HOT_WALLET_KEY and SWAPPER_V4");
    }
    align_swappers(cfg.hot_wallet_keys.len(), cfg.swapper_v4s.len())?;
    if cfg.swapper_v4s.iter().any(|address| address.is_zero()) {
        bail!("live mode requires HOT_WALLET_KEY and SWAPPER_V4");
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

async fn run_entry_worker(
    mut launch_rx: mpsc::Receiver<LaunchEvent>,
    trade_ctx: TradeContext,
) -> Result<()> {
    while let Some(event) = launch_rx.recv().await {
        if let Err(error) = handle_launch(event, trade_ctx.clone()).await {
            tracing::warn!(?error, "handle_launch failed");
        }
    }
    Ok(())
}

async fn run_api_server(bind: String, state: ApiState) -> Result<()> {
    let listener = TcpListener::bind(&bind)
        .await
        .with_context(|| format!("bind api server on {bind}"))?;
    tracing::info!(bind = %bind, "api server listening");
    axum::serve(listener, api::router(state))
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

async fn run_stale_drip_ticker(store: Store, runtime: RuntimeState) {
    let mut ticker = time::interval(STALE_DRIP_INTERVAL);
    let mut needs_reload = false;
    loop {
        ticker.tick().await;
        stale_drip_tick(&store, &runtime, &mut needs_reload).await;
    }
}

async fn stale_drip_tick(store: &Store, runtime: &RuntimeState, needs_reload: &mut bool) {
    match store.disable_stale_drip_senders(Utc::now()).await {
        Ok(count) if count > 0 => *needs_reload = true,
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(?error, "disable stale drip senders");
            *needs_reload = true;
        }
    }
    if *needs_reload {
        match runtime.reload_from_store(store).await {
            Ok(()) => *needs_reload = false,
            Err(error) => {
                tracing::warn!(?error, "reload runtime after stale drip disable");
            }
        }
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
    use chrono::Utc;
    use instant_sniper::store::{FillSide, NewFill, NewPosition, PendingExit, PositionStatus};
    use instant_sniper::types::{default_exit_profile, DetectSource};
    use std::sync::{Mutex, OnceLock};
    use tempfile::NamedTempFile;

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[tokio::test]
    async fn boot_smoke_requires_live_wallet_and_swapper() {
        let db = NamedTempFile::new().unwrap();
        let database_url = format!("sqlite://{}", db.path().display());
        let err = match boot_with_env_for_test(&database_url, "", "").await {
            Ok(_) => panic!("boot should reject missing live wallet config"),
            Err(err) => err,
        };
        assert!(
            err.to_string()
                .contains("live mode requires HOT_WALLET_KEY and SWAPPER_V4"),
            "unexpected error: {err:#}"
        );
    }

    #[tokio::test]
    async fn persisted_pending_exit_restores_nonce_guard_before_strategy_start() {
        let db = NamedTempFile::new().unwrap();
        let database_url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&database_url).await.unwrap();
        let wallet_a: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let wallet_b: Address = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .parse()
            .unwrap();
        let opened_at = Utc::now();
        let position_id = store
            .commit_buy_entry(
                &NewPosition {
                    token: "0x1111111111111111111111111111111111111111"
                        .parse()
                        .unwrap(),
                    sender: "0x2222222222222222222222222222222222222222"
                        .parse()
                        .unwrap(),
                    pool_id: "pool-restart".to_owned(),
                    pool_key_json: "{}".to_owned(),
                    detect_source: DetectSource::Feed,
                    entry_tx: None,
                    entry_price: 1.0,
                    original_tokens: 10.0,
                    remaining_tokens: 10.0,
                    peak_price: 1.0,
                    last_mark_price: 1.0,
                    exit: default_exit_profile(),
                    legs_fired: vec![false, false],
                    opened_at,
                    status: PositionStatus::Open,
                    realized_pnl_eth: 0.0,
                    manual_flat_requested: false,
                },
                &NewFill {
                    position_id: 0,
                    side: FillSide::Buy,
                    tokens: 10.0,
                    eth: 10.0,
                    reason: None,
                    tx_hash: Some(format!("0x{:064x}", 2)),
                    at: opened_at,
                    day_utc: "2026-08-14".to_owned(),
                    realized_pnl_eth_delta: 0.0,
                },
                wallet_b,
            )
            .await
            .unwrap();
        store
            .set_pending_exit(
                position_id,
                &PendingExit {
                    tx_hash: Some(format!("0x{:064x}", 3)),
                    nonce: Some(12),
                    requested_tokens: 5.0,
                    token_balance_before_wei: "10".to_owned(),
                    native_balance_before_wei: "20".to_owned(),
                    confirmed_fill_tokens: None,
                    confirmed_fill_eth: None,
                    reason: "tp_leg:0".to_owned(),
                    requested_at: Utc::now(),
                },
            )
            .await
            .unwrap();
        let nonce_a = Arc::new(NonceManager::seed_at(13));
        let nonce_b = Arc::new(NonceManager::seed_at(13));

        restore_pending_exit_nonce_guards(
            store.list_open_positions().await.unwrap(),
            |wallet_address| {
                if wallet_address == Some(wallet_b) {
                    Some(Arc::clone(&nonce_b))
                } else if wallet_address == Some(wallet_a) {
                    Some(Arc::clone(&nonce_a))
                } else {
                    None
                }
            },
        )
        .unwrap();

        let stuck = nonce_b
            .stuck()
            .expect("pending exit should freeze wallet B");
        assert_eq!(stuck.nonce, 12);
        assert!(stuck.exit_reconciliation);
        assert!(nonce_a.stuck().is_none());
    }

    #[tokio::test]
    async fn stale_drip_tick_retries_reload_when_disable_already_applied() {
        use alloy::primitives::Address;
        use instant_sniper::runtime::RuntimeState;
        use instant_sniper::types::{exit_profile_for_mode, ExitMode, SenderConfig, SenderSource};

        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        let now = Utc::now();
        let armed_at = now - chrono::Duration::hours(49);
        let addr: Address = "0xdddddddddddddddddddddddddddddddddddddddd"
            .parse()
            .unwrap();
        store
            .upsert_sender(&SenderConfig {
                address: addr,
                enabled: true,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: SenderSource::Drip,
                drip_from: None,
                drip_eth: None,
                last_event: None,
                armed_at: None,
            })
            .await
            .unwrap();
        store.set_sender_armed_at(addr, armed_at).await.unwrap();

        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!(runtime.snapshot().senders.get(&addr).unwrap().enabled);

        store.disable_stale_drip_senders(now).await.unwrap();
        let mut needs_reload = true;

        stale_drip_tick(&store, &runtime, &mut needs_reload).await;

        assert!(!needs_reload);
        assert!(!runtime.snapshot().senders.get(&addr).unwrap().enabled);
    }

    async fn boot_with_env_for_test(
        database_url: &str,
        hot_wallet_key: &str,
        swapper_v4: &str,
    ) -> Result<BootResources> {
        let _guard = env_lock().lock().unwrap();
        let keys = [
            "INSTANT_SNIPER_SKIP_DOTENV",
            "DATABASE_URL",
            "SEQUENCER_FEED_WS",
            "ALCHEMY_WS",
            "ALCHEMY_RPC",
            "PUBLIC_RPC",
            "HOT_WALLET_KEY",
            "SWAPPER_V4",
            "POOL_MANAGER",
            "LIQUIDITY_LAUNCHER",
            "INSTANT_STRATEGY",
            "SERVER_BIND",
            "ADMIN_TOKEN",
        ];
        let saved: Vec<_> = keys
            .iter()
            .map(|key| ((*key).to_owned(), std::env::var(key).ok()))
            .collect();

        for key in &keys {
            unsafe { std::env::remove_var(key) };
        }
        unsafe {
            std::env::set_var("INSTANT_SNIPER_SKIP_DOTENV", "1");
            std::env::set_var("DATABASE_URL", database_url);
            std::env::set_var("HOT_WALLET_KEY", hot_wallet_key);
            std::env::set_var("SWAPPER_V4", swapper_v4);
        }

        let result = boot_from_env().await;

        for (key, value) in saved {
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
        result
    }
}
