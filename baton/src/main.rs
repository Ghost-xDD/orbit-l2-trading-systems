use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use baton::api::{self, ApiState};
use baton::config::{lamports, Config};
use baton::exec::live::{parse_hot_wallet_key, LiveSwapExec, PoolCache};
use baton::exec::{JitoSender, SwapExec};
use baton::feed::{
    load_or_seed_follow, park_empty_yellowstone, run_yellowstone_forever, FeedHealth,
};
use baton::follow::HopKnobs;
use baton::position::manager::{mark_interval_ms, tick_opens};
use baton::runtime::RuntimeState;
use baton::store::Store;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    run().await
}

async fn run() -> Result<()> {
    let cfg = Config::from_env().context("load env config")?;
    let store = Store::open(&cfg.database_url)
        .await
        .context("open sqlite")?;
    let follow = load_or_seed_follow(&store, cfg.baton_seed.as_deref(), unix_now())
        .await
        .context("load follow")?;
    let runtime = RuntimeState::boot(cfg.buy_sol, cfg.jito_tip_sol);
    if let Some(g) = store.load_globals().await.context("load globals")? {
        runtime.apply_globals(&g);
    }
    runtime.set_pin(follow.pin);
    debug_assert!(!runtime.snapshot().armed);
    debug_assert!(runtime.snapshot().dry_run);

    let knobs = HopKnobs::from_config(&cfg);
    let pools = PoolCache::default();
    let secret = match cfg.hot_wallet_key.trim() {
        "" => None,
        raw => Some(parse_hot_wallet_key(raw).context("HOT_WALLET_KEY")?),
    };
    let sender = JitoSender::new(
        cfg.jito_block_engine.clone(),
        lamports(cfg.jito_tip_sol),
        cfg.rpc_url.clone(),
    );
    let live = LiveSwapExec::new(
        secret,
        sender,
        cfg.rpc_url.clone(),
        pools.clone(),
        runtime.clone(),
    );
    let wallet_pk = live.wallet_pubkey();
    let wallet_pubkey = wallet_pk.map(|p| p.to_string());
    let exec: Arc<dyn SwapExec> = Arc::new(live);

    let follow = Arc::new(Mutex::new(follow));
    let wallet_sol = Arc::new(std::sync::Mutex::new("—".into()));
    let feed_health = Arc::new(std::sync::Mutex::new(FeedHealth::default()));
    if let Some(pk) = wallet_pk {
        baton::exec::live::spawn_wallet_sol_poller(pk, Arc::clone(&wallet_sol));
    }
    let api_state = ApiState::new(store.clone(), runtime.clone(), cfg.admin_token.clone())
        .with_pending_ttl(i64::try_from(cfg.pending_ttl_secs).unwrap_or(120))
        .with_wallet_sol_cell(Arc::clone(&wallet_sol))
        .with_feed_health_cell(Arc::clone(&feed_health))
        .with_wallet_pubkey(wallet_pubkey)
        .with_follow(Arc::clone(&follow))
        .with_exec(Arc::clone(&exec));

    let bind = cfg.server_bind.clone();
    let api_handle = tokio::spawn(run_api_server(bind, api_state));

    let manager_store = store.clone();
    let manager_rt = runtime.clone();
    let manager_exec = Arc::clone(&exec);
    let manager_handle = tokio::spawn(async move {
        run_manager_loop(manager_store, manager_rt, manager_exec).await;
    });

    let feed_handle = if cfg.yellowstone_endpoint.trim().is_empty() {
        tracing::warn!("yellowstone unset; dashboard only");
        tokio::spawn(park_empty_yellowstone())
    } else {
        let endpoint = cfg.yellowstone_endpoint.clone();
        let x_token = std::env::var("YELLOWSTONE_X_TOKEN")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let feed_follow = Arc::clone(&follow);
        let feed_store = store.clone();
        let feed_rt = runtime.clone();
        let feed_exec = Arc::clone(&exec);
        let feed_pools = pools.clone();
        tokio::spawn(async move {
            run_yellowstone_forever(
                endpoint,
                x_token,
                feed_follow,
                knobs,
                feed_store,
                feed_rt,
                feed_exec,
                feed_pools,
                feed_health,
            )
            .await;
            Ok::<(), anyhow::Error>(())
        })
    };

    tokio::select! {
        result = api_handle => result.context("join api")??,
        result = manager_handle => result.context("join manager")?,
        result = feed_handle => result.context("join feed")??,
        signal = tokio::signal::ctrl_c() => signal.context("ctrl-c")?,
    }
    Ok(())
}

async fn run_api_server(bind: String, state: ApiState) -> Result<()> {
    let listener = TcpListener::bind(&bind)
        .await
        .with_context(|| format!("bind api on {bind}"))?;
    tracing::info!(bind = %bind, "api server listening");
    axum::serve(listener, api::router(state))
        .await
        .context("serve api")
}

async fn run_manager_loop(store: Store, rt: RuntimeState, exec: Arc<dyn SwapExec>) {
    loop {
        let sleep_ms = match store.load_open_position().await {
            Ok(Some(pos)) => {
                let held_ms = unix_now()
                    .saturating_sub(pos.marks.opened_at_unix)
                    .saturating_mul(1000) as u64;
                mark_interval_ms(pos.marks.seatbelt_fired_at_unix.is_some(), held_ms)
            }
            _ => 1000,
        };
        tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        if let Err(error) = tick_opens(&store, &rt, exec.as_ref()).await {
            let error = baton::redact_error_urls(&error.to_string());
            tracing::warn!(error = %error, "manager tick failed");
        }
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,sqlx=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
}
