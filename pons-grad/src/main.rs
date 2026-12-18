use anyhow::{Context, Result};
use pons_grad::api::{self, ApiState};
use pons_grad::boot::{apply_operator_defaults, force_boot_disarmed, maybe_wallet_pool};
use pons_grad::rebalance::RebalanceGate;
use pons_grad::config::Config;
use pons_grad::detect::cache::PrefetchCache;
use pons_grad::entry::{run_event_loop, run_evict_loop, EventConsumer};
use pons_grad::position::manager::{recover_open_positions, run_manager_loop};
use pons_grad::runtime::RuntimeState;
use pons_grad::store::Store;
use pons_grad::watcher::run_watcher;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

const EVENT_QUEUE_CAPACITY: usize = 512;

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    run().await
}

async fn run() -> Result<()> {
    let cfg = Config::from_env().context("load env config")?;
    let store = Store::connect(&cfg.database_url)
        .await
        .context("connect store + migrate")?;
    let runtime = RuntimeState::new();
    force_boot_disarmed(&runtime);
    match store.load_operator_defaults().await {
        Ok(defaults) => apply_operator_defaults(&runtime, defaults),
        Err(error) => tracing::warn!(?error, "load operator defaults failed"),
    }

    let cache = PrefetchCache::new(store.clone(), runtime.clone());
    let loaded = cache
        .boot_load(unix_now())
        .await
        .context("boot-load prefetch cache")?;
    tracing::info!(loaded, "prefetch cache loaded");

    let pool = maybe_wallet_pool(&cfg).await;
    let cfg = Arc::new(cfg);
    let rebalance_gate: RebalanceGate = Arc::new(tokio::sync::Mutex::new(()));

    let open = recover_open_positions(&store)
        .await
        .context("recover open positions")?;
    tracing::info!(open, "open positions at boot");

    if let Some(pool_ref) = pool.clone() {
        let ctx = pons_grad::rebalance::rebalance_ctx(
            pool_ref,
            store.clone(),
            runtime.clone(),
            Arc::clone(&cfg),
            Arc::clone(&rebalance_gate),
        );
        if let Err(_err) = pons_grad::rebalance::try_rebalance_live(&ctx).await {
            tracing::warn!("boot rebalance failed");
        }
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(2));
            loop {
                ticker.tick().await;
                if let Err(_err) = pons_grad::rebalance::try_rebalance_live(&ctx).await {
                    tracing::warn!("rebalance ticker failed");
                }
            }
        });
    }

    let (event_tx, event_rx) = mpsc::channel(EVENT_QUEUE_CAPACITY);
    tokio::spawn(run_watcher(cfg.as_ref().clone(), runtime.clone(), event_tx));

    let mut consumer = EventConsumer::new(cache.clone(), runtime.clone(), store.clone())
        .with_config(Arc::clone(&cfg))
        .with_pool(pool.clone())
        .with_rebalance_gate(Arc::clone(&rebalance_gate));
    if let Err(error) = consumer.load_attempted().await {
        tracing::warn!(?error, "load attempted tokens failed");
    }
    let event_handle = tokio::spawn(run_event_loop(event_rx, consumer));
    tokio::spawn(run_manager_loop(
        store.clone(),
        Arc::clone(&cfg),
        runtime.clone(),
        pool.clone(),
        Some(Arc::clone(&rebalance_gate)),
    ));
    tokio::spawn(run_evict_loop(cache));

    let api_bind = cfg.server_bind.clone();
    let api_state = ApiState::new(
        store,
        runtime,
        cfg.admin_token.clone(),
        cfg.swapper_v4,
        pool.clone(),
    )
    .with_cfg(Arc::clone(&cfg))
    .with_rebalance_gate(Arc::clone(&rebalance_gate));
    let api_handle = tokio::spawn(run_api_server(api_bind, api_state));

    tokio::select! {
        result = event_handle => result.context("join event consumer")?,
        result = api_handle => result.context("join api server")??,
        signal = tokio::signal::ctrl_c() => signal.context("wait for ctrl-c")?,
    }

    Ok(())
}

async fn run_api_server(bind: String, state: ApiState) -> Result<()> {
    tracing::info!(bind = %bind, "api server listening");
    api::serve(&bind, state)
        .await
        .with_context(|| format!("serve api on {bind}"))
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

#[cfg(test)]
mod tests {
    #[test]
    fn feed_logs_do_not_include_ws_url() {
        let src = include_str!("feed/loop.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("feed loop production source");
        assert!(
            !src.contains("%ws_url") && !src.contains("ws_url ="),
            "feed must not log the sequencer URL"
        );
    }

    #[test]
    fn main_keeps_wallet_pool_and_does_not_drop_it() {
        let src = include_str!("main.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("main production source");
        assert!(src.contains("with_pool(pool.clone())"));
        assert!(src.contains("run_manager_loop"));
        assert!(!src.contains("let _pool = maybe_wallet_pool"));
        assert!(src.contains("force_boot_disarmed"));
        assert!(src.contains("run_evict_loop"));
    }
}
