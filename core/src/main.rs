use anyhow::Result;
use radar_core::supervise::{spawn_supervised, Heartbeat};
use radar_core::{chain, config, control, detector, server, store};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

/// Staleness thresholds per supervised task. Comfortably above each task's
/// natural beat cadence so normal operation never reads as degraded, but tight
/// enough that a genuine stall (dead WS feed, wedged scheduler) shows up.
const INGESTION_STALENESS: Duration = Duration::from_secs(300); // ~4 launches/min observed
const OUTCOME_STALENESS: Duration = Duration::from_secs(180); // 60s tick cadence
                                                              // Bounds the extra RPC hop added by deployer resolution (see `run_ingestion`)
                                                              // so a hung/slow provider can cost at most this long per launch, not stall
                                                              // the ingestion loop toward `INGESTION_STALENESS` and trigger a supervisor
                                                              // restart over what is only a best-effort enrichment.
const DEPLOYER_RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
// Generous relative to the indexer's own idle tick (30s when unconfigured)
// and reconnect backoff (500ms): a real stall (dead WS, wedged backfill)
// should show up well before an operator would suspect a monitoring bug.
const V4_INDEXER_STALENESS: Duration = Duration::from_secs(120);

#[tokio::main]
async fn main() -> Result<()> {
    // `with_env_filter("info")` takes a literal directive, NOT the `RUST_LOG`
    // env var — setting `RUST_LOG` had no effect. `try_from_default_env` reads
    // `RUST_LOG` when set, and otherwise falls back to a default that also
    // downgrades alloy's reconnect logging: a momentary network drop fires an
    // `ERROR`+`INFO` pair per open WS subscription, producing hundreds of log
    // lines per incident that bury genuine `gate`/`outcomes` warnings.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("info,alloy_transport_ws=warn,alloy_pubsub=warn")
    });
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let cfg = config::Config::from_env()?;
    // Fails OPEN, not closed (see `Config::admin_token`'s doc comment) — an
    // operator who forgets to set this doesn't get a boot failure, just an
    // unauthenticated `/control/*` + `/wallet/balance`. Loud enough that it's
    // not missed in a scrollback, but never fatal: local dev with no token
    // configured is the expected, common case.
    if cfg.admin_token.is_empty() {
        tracing::warn!(
            "RADAR_ADMIN_TOKEN is unset — /control/* and /wallet/balance are UNAUTHENTICATED. \
             Fine for local dev; set it before exposing this server beyond a trusted network (see docs/DEPLOYMENT.md)."
        );
    }
    let store = store::Store::connect(&cfg.database_url).await?;
    let (events_tx, _) = broadcast::channel::<String>(1024);

    // Control state (master switch + kill switch), loaded from the persistent
    // `control` row so a restart resumes the operator's last setting.
    let control = control::ControlState::load(&store, &cfg.exec_mode).await?;
    tracing::info!(
        mode = control.mode().as_str(),
        killed = control.is_killed(),
        "control state loaded"
    );

    // Directory of running position managers (M4 Task 4.2), so the pipeline's
    // confirmation-add check can reach a specific position's manager task —
    // see `execution::ManagerRegistry`.
    let registry = radar_core::execution::ManagerRegistry::new();

    // Live send path (M3): built once at boot when a hot wallet key is
    // configured, then shared (cloned) into every manager that needs it —
    // `HotWallet`/`NonceManager` are both cheap to clone (small signer /
    // Arc-backed atomic counter respectively). `None` keeps the whole
    // process paper-only, exactly as before M3.
    let wallet = if !cfg.hot_wallet_key.trim().is_empty() {
        match radar_core::execution::wallet::HotWallet::from_cfg(&cfg) {
            Ok(hw) => match radar_core::execution::executor::NonceManager::seed(&hw).await {
                Ok(nonce) => {
                    tracing::info!(address = %hw.address, "live wallet configured; live entries enabled");
                    Some((hw, nonce))
                }
                Err(e) => {
                    tracing::error!(?e, "failed to seed nonce manager for configured hot wallet; live entries disabled");
                    None
                }
            },
            Err(e) => {
                tracing::error!(
                    ?e,
                    "failed to load hot wallet from config; live entries disabled"
                );
                None
            }
        }
    } else {
        None
    };

    // Crash recovery (execution-plan M1, Task 1.4): respawn a watcher for every
    // position that was still open when we last stopped, so a restart can never
    // strand one. Runs before the server binds.
    radar_core::execution::recover_open_positions(
        &cfg,
        &store,
        &events_tx,
        &control,
        &registry,
        wallet.clone(),
    )
    .await;

    // Funding-source resolver (M2): a background worker that traces each buyer's
    // true originator + first funder off the hot path. Requires Alchemy (the
    // `alchemy_getAssetTransfers` method is Alchemy-only), so it is only spawned
    // — and senders only handed to the pipeline — when Alchemy is configured;
    // otherwise funding stays unresolved, exactly as before M2. The sender lives
    // for the process lifetime (held by the ingestion task) so the channel never
    // closes under the resolver.
    let alchemy_ready = !cfg.alchemy_rpc.contains("REPLACE") && !cfg.alchemy_rpc.is_empty();
    let funding_tx = if alchemy_ready {
        let (tx, rx) = mpsc::channel::<radar_core::funding::FundingRequest>(1024);
        tokio::spawn(radar_core::funding::run_funding_resolver(
            cfg.clone(),
            store.clone(),
            rx,
        ));
        Some(tx)
    } else {
        tracing::warn!("Alchemy not configured; funding-source resolution disabled (scores stay funding-unresolved)");
        None
    };

    // Entry head (supervised): `STRATEGY` selects which one drives new
    // positions — `scanner` (legacy PoolCreated -> gate -> score ->
    // decide_entry, beats the heartbeat per launch — a genuinely dead feed
    // stops beating and `/health` goes degraded, the "green but dead" fix) or
    // `copytrade` (leader_watcher -> resolve_launch -> copy_enter, beats on
    // its own read/keepalive tick since roster-filtered leader trades are
    // sparse — see `copytrade::watcher`). Both feed the same unchanged exit
    // engine/executor/store/dashboard below; this only swaps how positions
    // get opened. See
    // docs/superpowers/plans/2026-07-23-copytrade-follower.md. Fails loud on
    // an unrecognized value rather than silently picking one, mirroring
    // `ExecMode::parse`.
    // Roster loaded unconditionally (cheap — one DB query), not just under
    // `STRATEGY=copytrade`: the admin `/control/leaders` endpoints (M4) and
    // dashboard panel must work the same way regardless of which strategy is
    // currently driving entries, so an operator can stage/edit next roster
    // while running `scanner`, or vice versa. The `leaders` table itself is
    // DB-backed (migration `0014`), seeded from `COPY_LEADERS` on first boot
    // only — see `RosterState::load`.
    let roster =
        radar_core::copytrade::roster::RosterState::load(&store, &cfg.copy_leaders).await?;

    let entry_head_probe = match cfg.strategy.as_str() {
        "scanner" => {
            let factory: alloy::primitives::Address = detector::V3_FACTORY.parse()?;
            let store = store.clone();
            let events = events_tx.clone();
            let cfg = cfg.clone();
            let ws = cfg.alchemy_ws.clone();
            let funding_tx = funding_tx.clone();
            let control = Arc::clone(&control);
            let registry = registry.clone();
            let wallet = wallet.clone();
            spawn_supervised("ingestion", INGESTION_STALENESS, move |hb: Heartbeat| {
                let store = store.clone();
                let events = events.clone();
                let cfg = cfg.clone();
                let ws = ws.clone();
                let funding_tx = funding_tx.clone();
                let control = Arc::clone(&control);
                let registry = registry.clone();
                let wallet = wallet.clone();
                async move {
                    run_ingestion(
                        ws, factory, store, events, cfg, funding_tx, control, registry, wallet, hb,
                    )
                    .await;
                }
            })
        }
        "copytrade" => {
            // M1: real roster-filtered WS subscription -> resolve_launch ->
            // filters -> copy_enter / ManagerCommand::LeaderSell — see
            // `copytrade::watcher`.
            let staleness = Duration::from_secs(cfg.leader_ws_staleness_secs);
            let cfg = cfg.clone();
            let store = store.clone();
            let events = events_tx.clone();
            let control = Arc::clone(&control);
            let registry = registry.clone();
            let roster = Arc::clone(&roster);
            let wallet = wallet.clone();
            spawn_supervised("leader_watcher", staleness, move |hb: Heartbeat| {
                let cfg = cfg.clone();
                let store = store.clone();
                let events = events.clone();
                let control = Arc::clone(&control);
                let registry = registry.clone();
                let roster = Arc::clone(&roster);
                let wallet = wallet.clone();
                async move {
                    radar_core::copytrade::watcher::run(
                        cfg, store, events, control, registry, roster, wallet, hb,
                    )
                    .await;
                }
            })
        }
        other => anyhow::bail!("invalid STRATEGY '{other}' (want scanner|copytrade)"),
    };

    // Outcome tracker (supervised): re-checks launched tokens at 5m/1h/24h and
    // labels them rugged/died/survived/ran into the `outcomes` table. This is
    // analytics only (Phase-2 tuning dataset) and NOT part of live trading or
    // the safety gate, so it can be paused for cost control via
    // OUTCOME_TRACKER_ENABLED=false without affecting any trade path.
    let mut health_probes = vec![entry_head_probe];
    if cfg.outcome_tracker_enabled {
        let store = store.clone();
        let cfg = cfg.clone();
        let outcome_probe = spawn_supervised(
            "outcome_tracker",
            OUTCOME_STALENESS,
            move |hb: Heartbeat| radar_core::outcomes::run_tracker(store.clone(), cfg.clone(), hb),
        );
        health_probes.push(outcome_probe);
    } else {
        tracing::warn!(
            "outcome tracker DISABLED (OUTCOME_TRACKER_ENABLED=false): analytics labelling paused, no live-trading/safety impact"
        );
    }

    // Float autorebalancer (supervised, 2026-07-30): periodic Hot/V2/V3/V4
    // float top-up per `FLOAT_MIN_*`/`FLOAT_TARGET_*`. Master switch is the
    // dashboard-toggleable `control.float_rebalance_enabled`
    // (`/control/float-rebalance`), NOT a boot-time flag — this task always
    // runs when a live wallet exists (same posture as `copy_allow_v2`'s live
    // path always being wired, just gated), and cheaply no-ops every tick
    // while the switch is off (the default). See `execution::rebalance`'s
    // doc comment for the policy and `copytrade::watcher`'s
    // `v2_insufficient_float`/`v4_insufficient_float` classify branches for
    // the reactive half of this (fired inline, not spawned here). Staleness
    // threshold follows `spawn_supervised`'s "~3x beat interval" sizing,
    // floored so a fast test-tuned interval doesn't make `/health` flap.
    if let Some(w) = wallet.clone() {
        let cfg2 = cfg.clone();
        let control2 = Arc::clone(&control);
        let state = radar_core::execution::rebalance::RebalanceState::global();
        let staleness =
            Duration::from_secs(cfg.float_rebalance_interval_secs.saturating_mul(3).max(180));
        let rebalance_probe =
            spawn_supervised("float_rebalancer", staleness, move |hb: Heartbeat| {
                let cfg2 = cfg2.clone();
                let control2 = Arc::clone(&control2);
                let w = w.clone();
                let state = state.clone();
                async move {
                    radar_core::execution::rebalance::run(cfg2, w, control2, state, hb).await;
                }
            });
        health_probes.push(rebalance_probe);
    }

    // V4 pool indexer (supervised): pre-warms `v4_pools` from `PoolManager`
    // `Initialize` events so a pool's first observed trade doesn't pay a
    // live RPC lookup (2026-07-26 plan, Phase 1 follow-up). Idles harmlessly
    // (still beats) when `V4_POOL_MANAGER` is unset — see `venues::indexer`.
    {
        let store = store.clone();
        let cfg = cfg.clone();
        let indexer_probe = spawn_supervised(
            "v4_pool_indexer",
            V4_INDEXER_STALENESS,
            move |hb: Heartbeat| radar_core::venues::indexer::run(cfg.clone(), store.clone(), hb),
        );
        health_probes.push(indexer_probe);
    }

    // Server.
    let app = server::router(server::AppState {
        events: events_tx,
        control,
        store,
        cfg: cfg.clone(),
        health: Arc::new(health_probes),
        registry,
        wallet,
        roster,
    });
    let listener = tokio::net::TcpListener::bind(&cfg.server_bind).await?;
    tracing::info!(bind = %cfg.server_bind, "serving");
    axum::serve(listener, app).await?;
    Ok(())
}

/// The supervised ingestion unit: (re)establish the PoolCreated subscription and
/// drain it into the pipeline. Returning (feed ended, channel closed) causes the
/// supervisor to restart the whole thing.
#[allow(clippy::too_many_arguments)] // internal orchestration wiring; a struct adds no clarity
async fn run_ingestion(
    ws_url: String,
    factory: alloy::primitives::Address,
    store: store::Store,
    events: broadcast::Sender<String>,
    cfg: config::Config,
    funding_tx: Option<mpsc::Sender<radar_core::funding::FundingRequest>>,
    control: Arc<control::ControlState>,
    registry: radar_core::execution::ManagerRegistry,
    wallet: Option<(
        radar_core::execution::wallet::HotWallet,
        radar_core::execution::executor::NonceManager,
    )>,
    heartbeat: Heartbeat,
) {
    let (log_tx, mut log_rx) = mpsc::channel(256);
    let feed = tokio::spawn(chain::ingestion::stream_logs(ws_url, factory, log_tx));
    // Resolved once, not per-launch: same RPC endpoint `pipeline::run` picks
    // for the gate itself — deployer capture below is a cheap extra hop on
    // that same endpoint, not a new one to configure.
    let rpc = radar_core::execution::pick_rpc(&cfg);

    while let Some(log) = log_rx.recv().await {
        heartbeat.beat();
        let Some(mut launch) = detector::launch_from_log(&log) else {
            continue;
        };
        // Deployer capture (docs/EDGE-ANALYSIS.md §7): the EOA that submitted
        // the PoolCreated tx, resolved at detection time so it's on the launch
        // BEFORE it's ever persisted or handed to the pipeline's blocklist
        // check. Best-effort and bounded (`DEPLOYER_RESOLVE_TIMEOUT`) — a
        // resolution miss, timeout, or RPC error just leaves `deployer: None`,
        // exactly like before this feature existed; never blocks ingestion.
        if let Some(tx_hash) = log.transaction_hash {
            match tokio::time::timeout(
                DEPLOYER_RESOLVE_TIMEOUT,
                chain::resolve_tx_sender(&rpc, tx_hash),
            )
            .await
            {
                Ok(Ok(Some(from))) => launch.deployer = Some(format!("{from:#x}").to_lowercase()),
                Ok(Ok(None)) => {
                    tracing::debug!(token = %launch.token_address, "deployer resolution: pool-creation tx not found yet")
                }
                Ok(Err(e)) => {
                    tracing::debug!(token = %launch.token_address, ?e, "deployer resolution failed; proceeding without it")
                }
                Err(_) => {
                    tracing::debug!(token = %launch.token_address, "deployer resolution timed out; proceeding without it")
                }
            }
        }
        if let Err(e) = store.insert_launch(&launch).await {
            tracing::warn!(token = %launch.token_address, ?e, "failed to persist launch; skipping");
            continue;
        }
        // Best-effort symbol for the dashboard (migration `0021`) — never
        // blocks ingestion, same posture as deployer resolution above.
        if let Ok(token_addr) = launch.token_address.parse() {
            let gmgn = (!cfg.gmgn_api_key.is_empty()).then_some(cfg.gmgn_api_key.as_str());
            if store
                .get_token_symbol(&launch.token_address)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                match chain::resolve_token_symbol(&rpc, token_addr, gmgn).await {
                    Ok(Some(symbol)) => {
                        if let Err(e) = store.set_token_symbol(&launch.token_address, &symbol).await
                        {
                            tracing::debug!(token = %launch.token_address, ?e, "failed to persist token_symbol (non-fatal)");
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::debug!(token = %launch.token_address, ?e, "token_symbol resolve failed (non-fatal)")
                    }
                }
            }
        }
        match serde_json::to_string(&launch) {
            Ok(json) => {
                let _ = events.send(json);
            }
            Err(e) => tracing::error!(?e, "failed to serialize launch event"),
        }
        // Safety gate + scoring run per launch; fire-and-forget per-launch tasks
        // (short-lived, not part of the supervised long-loop set).
        tokio::spawn(radar_core::pipeline::run(
            store.clone(),
            events.clone(),
            cfg.clone(),
            launch,
            funding_tx.clone(),
            Arc::clone(&control),
            registry.clone(),
            wallet.clone(),
        ));
    }

    tracing::error!("ingestion channel closed; consumer exiting (supervisor will restart)");
    feed.abort();
}
