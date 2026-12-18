use crate::config::Config;
use crate::detect::{
    callback_arm_candidate, callback_desk_banks, callback_resolve_sleep,
    callback_trace_should_retry, classify_callback, classify_callback_drain, classify_drip,
    classify_hopper_out, classify_leader_out, decode_leftover_batch, discovered_callback_sink,
    fail_open_is_contract, fail_open_is_fresh, is_rpc_capacity_error, looks_like_copy,
    looks_like_fat_copy, looks_like_leftover_code, parse_call_tracer, rpc_fallback_resume_cursor,
    rpc_fallback_should_crawl, should_fetch_callback_internals, should_keep_callback_tx,
    should_notice_callback_sink, should_upsert_discovered_sink, wei_to_eth, AttemptDedup,
    CallbackDecision, CallbackHop, CopySignal, DestStatus, DripDecision, HopperOut, LeaderOut,
    TraceDedup, CALLBACK_BUY_WETH, CALLBACK_COPY_MIN_WEI, FAT_COPY_WEI,
};
use crate::feed::{run_feed_forever, FeedTx};
use crate::runtime::RuntimeState;
use crate::store::Store;
use crate::types::{
    exit_profile_for_mode, CallbackSink, DetectSource, ExitMode, LeaderSource, SenderConfig,
};
use crate::wallet::{cheap_http, cheap_rpc_url, trace_rpc_url};
use alloy::primitives::{Address, Bytes, B256, U256};
use alloy::providers::{Provider, ProviderBuilder};
use anyhow::{Context, Result};
use std::sync::Arc;
use std::sync::Once;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const FEED_QUEUE_CAPACITY: usize = 256;
const RPC_POLL_INTERVAL: Duration = Duration::from_secs(2);
const RPC_BACKFILL_BLOCKS: u64 = 2;
const CODE_CHECK_TIMEOUT: Duration = Duration::from_millis(200);
const SINK_CODE_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

fn copy_min_wei(source: LeaderSource) -> u128 {
    match source {
        LeaderSource::Callback => CALLBACK_COPY_MIN_WEI,
        _ => FAT_COPY_WEI,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SinkPersist {
    Skipped,
    NotContract,
    CheckFailed,
    Written,
}

fn callback_extra_after_persist(
    candidate: Option<Address>,
    persist: Result<SinkPersist, ()>,
) -> Option<Address> {
    match persist {
        Ok(SinkPersist::Written) | Ok(SinkPersist::CheckFailed) | Err(()) => candidate,
        Ok(SinkPersist::NotContract) | Ok(SinkPersist::Skipped) => None,
    }
}

static EMPTY_CODE_RPC_URL_LOG: Once = Once::new();

#[derive(Debug, Clone, Copy)]
enum DripApply {
    ArmLeader {
        from: Address,
        to: Address,
        eth: f64,
    },
    ReenableLeader {
        from: Address,
        to: Address,
        eth: f64,
    },
    WatchHopper {
        from: Address,
        to: Address,
        eth: f64,
    },
    NoteLastOut {
        from: Address,
        to: Address,
        eth: f64,
    },
}

#[derive(Debug, Clone)]
pub struct CopyEvent {
    pub signal: CopySignal,
    pub detect_source: DetectSource,
    pub detected_at: Instant,
}

pub async fn run_watcher(
    cfg: Config,
    runtime: RuntimeState,
    store: Store,
    out: mpsc::Sender<CopyEvent>,
) {
    let dedup = Arc::new(AttemptDedup::new());
    let traces = TraceDedup::new();
    let (feed_tx, mut feed_rx) = mpsc::channel(FEED_QUEUE_CAPACITY);

    let feed_runtime = runtime.clone();
    let feed_filter = Arc::new(move |tx: &FeedTx| {
        if feed_runtime.watch_set().contains(&tx.from) {
            return true;
        }
        let sinks: Vec<Address> = feed_runtime.callback_sink_set().into_iter().collect();
        let banks = callback_desk_banks();
        should_keep_callback_tx(tx.from, tx.to, tx.value, &sinks, &banks)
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
    let rpc_store = store.clone();
    let rpc_dedup = Arc::clone(&dedup);
    let rpc_traces = traces.clone();
    let rpc_out = out.clone();
    tokio::spawn(async move {
        if let Err(error) = run_rpc_fallback_forever(
            rpc_cfg,
            rpc_runtime,
            rpc_store,
            rpc_dedup,
            rpc_traces,
            rpc_out,
        )
        .await
        {
            tracing::warn!(?error, "rpc fallback exited");
        }
    });

    while let Some(feed_tx) = feed_rx.recv().await {
        handle_tx(
            &cfg,
            &runtime,
            &store,
            &dedup,
            &traces,
            DetectSource::Feed,
            feed_tx,
            &out,
        )
        .await;
    }
}

async fn handle_tx(
    cfg: &Config,
    runtime: &RuntimeState,
    store: &Store,
    dedup: &AttemptDedup,
    traces: &TraceDedup,
    source: DetectSource,
    tx: FeedTx,
    out: &mpsc::Sender<CopyEvent>,
) {
    let snap = runtime.snapshot();
    let treasuries: Vec<Address> = snap
        .treasuries
        .values()
        .filter(|t| t.enabled)
        .map(|t| t.address)
        .collect();

    let from_is_callback = snap
        .senders
        .get(&tx.from)
        .is_some_and(|sender| sender.source == LeaderSource::Callback);
    let dest_is_callback = tx
        .to
        .and_then(|to| snap.senders.get(&to))
        .is_some_and(|sender| sender.source == LeaderSource::Callback);

    if snap.copy_leftover && snap.auto_arm_from_drips && !from_is_callback && !dest_is_callback {
        let dest = match tx.to.and_then(|to| snap.senders.get(&to)) {
            Some(sender) if sender.enabled => DestStatus::EnabledLeader,
            Some(_) => DestStatus::DisabledLeader,
            None => DestStatus::Unknown,
        };
        let from_is_leader = snap
            .senders
            .get(&tx.from)
            .is_some_and(|sender| sender.enabled);
        let apply = match classify_drip(tx.from, tx.to, tx.value, &treasuries, dest) {
            DripDecision::ArmLeader { to, eth } => Some(DripApply::ArmLeader {
                from: tx.from,
                to,
                eth,
            }),
            DripDecision::ReenableLeader { to, eth } => Some(DripApply::ReenableLeader {
                from: tx.from,
                to,
                eth,
            }),
            DripDecision::WatchHopper { to, eth } => Some(DripApply::WatchHopper {
                from: tx.from,
                to,
                eth,
            }),
            DripDecision::Skip("spray hub") => tx.to.map(|to| DripApply::NoteLastOut {
                from: tx.from,
                to,
                eth: wei_to_eth(tx.value),
            }),
            DripDecision::Skip(_) => {
                match classify_leader_out(from_is_leader, tx.to, tx.value, dest) {
                    LeaderOut::WatchHopper { to, eth } => Some(DripApply::WatchHopper {
                        from: tx.from,
                        to,
                        eth,
                    }),
                    LeaderOut::ReenableLeader { to, eth } => Some(DripApply::ReenableLeader {
                        from: tx.from,
                        to,
                        eth,
                    }),
                    LeaderOut::Skip(_) => match classify_hopper_out(
                        !from_is_leader && snap.hoppers.contains(&tx.from),
                        tx.to,
                        tx.value,
                        dest,
                    ) {
                        HopperOut::ArmLeader { to, eth } => Some(DripApply::ArmLeader {
                            from: tx.from,
                            to,
                            eth,
                        }),
                        HopperOut::ReenableLeader { to, eth } => Some(DripApply::ReenableLeader {
                            from: tx.from,
                            to,
                            eth,
                        }),
                        HopperOut::Skip(_) => None,
                    },
                }
            }
        };
        if let Some(apply) = apply {
            let store = store.clone();
            let runtime = runtime.clone();
            let cfg = cfg.clone();
            tokio::spawn(async move {
                if let Err(error) = apply_drip(&store, &runtime, &cfg, apply).await {
                    tracing::warn!(?error, "drip apply failed");
                }
            });
        }
    }

    let sinks: Vec<Address> = snap
        .callback_sinks
        .values()
        .filter(|sink| sink.enabled)
        .map(|sink| sink.address)
        .collect();
    let from_is_enabled_callback = snap
        .senders
        .get(&tx.from)
        .is_some_and(|sender| sender.enabled && sender.source == LeaderSource::Callback);
    if classify_callback_drain(from_is_enabled_callback, tx.to, tx.value, &sinks) {
        let last_event = format!("callback drain · {:.2}", wei_to_eth(tx.value));
        if let Err(error) = store.disable_callback_leader(tx.from, &last_event).await {
            tracing::warn!(?error, %tx.from, "callback drain disable failed");
        } else {
            let _ = store
                .append_event(
                    "callback_drain",
                    &format!(
                        "callback drain {0} {1:.2} ETH",
                        tx.from,
                        wei_to_eth(tx.value)
                    ),
                )
                .await;
            let _ = runtime.reload_from_store(store).await;
        }
    }
    let banks = callback_desk_banks();
    let known = runtime.callback_known_sinks();
    if snap.copy_callback
        && snap.auto_arm_from_drips
        && should_notice_callback_sink(tx.from, tx.to, tx.value, &known, &banks)
        && !should_fetch_callback_internals(tx.from, tx.to, tx.value, &sinks, &banks)
    {
        let store = store.clone();
        let runtime = runtime.clone();
        let cfg = cfg.clone();
        let from = tx.from;
        let sink = tx.to.expect("notice dest");
        let value = tx.value;
        tokio::spawn(async move {
            if let Err(error) =
                persist_discovered_sink(&cfg, &store, &runtime, from, sink, value).await
            {
                tracing::warn!(?error, %sink, "callback notice persist failed");
            }
        });
    }
    if snap.copy_callback
        && snap.auto_arm_from_drips
        && should_fetch_callback_internals(tx.from, tx.to, tx.value, &sinks, &banks)
    {
        let store = store.clone();
        let runtime = runtime.clone();
        let cfg = cfg.clone();
        let from = tx.from;
        let sink = tx.to.expect("sink recipient");
        let value = tx.value;
        let tx_hash = tx.tx_hash;
        let input = tx.input.clone();
        if traces.try_claim(tx_hash) {
            let traces = traces.clone();
            tokio::spawn(async move {
                let result =
                    resolve_callback_arm(&cfg, &store, &runtime, from, sink, value, tx_hash, input)
                        .await;
                traces.complete(tx_hash);
                if let Err(error) = result {
                    tracing::warn!(?error, %sink, %tx_hash, "callback resolve failed");
                }
            });
        }
    }

    let Some(signal) = looks_like_copy(&tx, cfg.weth, cfg.router, CALLBACK_COPY_MIN_WEI) else {
        return;
    };
    let Some(leader) = snap.senders.get(&signal.leader) else {
        return;
    };
    if !leader.enabled {
        return;
    }
    if !snap.copy_rail_on(leader.source) {
        return;
    }
    if signal.amount_in < U256::from(copy_min_wei(leader.source)) {
        return;
    }
    if !dedup.try_claim(signal.token, signal.leader) {
        return;
    }
    if out
        .send(CopyEvent {
            signal,
            detect_source: source,
            detected_at: Instant::now(),
        })
        .await
        .is_err()
    {
        dedup.abort(tx.from, tx.from);
    }
}

async fn apply_drip(
    store: &Store,
    runtime: &RuntimeState,
    cfg: &Config,
    apply: DripApply,
) -> Result<()> {
    if let DripApply::NoteLastOut { from, to, eth } = apply {
        store.record_hub_last_out(from, to, eth).await?;
        return Ok(());
    }
    if let DripApply::ArmLeader { to, .. } | DripApply::WatchHopper { to, .. } = apply {
        match tokio::time::timeout(CODE_CHECK_TIMEOUT, code_is_contract(cfg, to)).await {
            Ok(Ok(true)) => {
                store
                    .append_event("skip", &format!("skipped contract {to}"))
                    .await?;
                return Ok(());
            }
            Ok(Ok(false)) => {}
            Ok(Err(error)) => {
                tracing::warn!(role = "cheap", method = "eth_getCode", %to, ?error, "code-check-failed");
                store
                    .append_event("skip", &format!("code-check-failed {to}"))
                    .await?;
                return Ok(());
            }
            Err(_) => {
                tracing::warn!(role = "cheap", method = "eth_getCode", %to, "code-check-failed");
                store
                    .append_event("skip", &format!("code-check-failed {to}"))
                    .await?;
                return Ok(());
            }
        }
    }

    match apply {
        DripApply::ArmLeader { from, to, eth } => {
            arm_drip_leader(store, runtime, from, to, eth).await
        }
        DripApply::ReenableLeader { from, to, eth } => {
            reenable_drip_leader(store, runtime, from, to, eth).await
        }
        DripApply::WatchHopper { from, to, eth } => {
            watch_hopper(store, runtime, from, to, eth).await
        }
        DripApply::NoteLastOut { .. } => unreachable!(),
    }
}

fn inherited_buy_weth(via: &str, parent_buy_weth: Option<f64>, default_buy_weth: f64) -> f64 {
    if via.parse::<alloy::primitives::Address>().is_err() {
        return default_buy_weth;
    }
    match parent_buy_weth {
        Some(weight) if weight > 0.0 => weight,
        _ => default_buy_weth,
    }
}

async fn arm_drip_leader(
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    to: Address,
    eth: f64,
) -> Result<()> {
    let defaults = runtime.snapshot().defaults.clone();
    let hopper = store.get_hopper(from).await?;
    let parent_addr = hopper
        .as_ref()
        .and_then(|row| row.via.parse::<Address>().ok());
    let parent_buy = if let Some(parent) = parent_addr {
        store
            .list_senders()
            .await?
            .into_iter()
            .find(|row| row.address == parent)
            .map(|row| row.buy_weth)
    } else {
        None
    };
    let buy_weth = inherited_buy_weth(
        hopper.as_ref().map(|row| row.via.as_str()).unwrap_or(""),
        parent_buy,
        defaults.buy_weth,
    );
    let mode = hopper
        .as_ref()
        .and_then(|hopper| hopper.inherit_mode)
        .unwrap_or(ExitMode::Hybrid);
    let cfg = SenderConfig {
        address: to,
        enabled: true,
        buy_weth,
        gas_gwei: None,
        mode,
        exit: exit_profile_for_mode(mode).expect("preset exit profile"),
        source: LeaderSource::Drip,
        drip_from: Some(from),
        drip_eth: Some(eth),
        last_event: Some(format!(
            "{} · {:.2} ETH",
            crate::types::LeaderSource::Drip.badge(),
            eth
        )),
    };
    let armed_at = chrono::Utc::now();
    let parent_to_disable = hopper
        .as_ref()
        .and_then(|hopper| hopper.via.parse::<Address>().ok())
        .filter(|via| *via != to);
    store
        .arm_sender_cutover(&cfg, parent_to_disable, armed_at)
        .await?;
    store.record_hub_last_out(from, to, eth).await?;
    store
        .append_event("drip", &format!("drip armed {to} from {from} {eth:.2} ETH"))
        .await?;
    runtime.reload_from_store(store).await?;
    tracing::info!(%to, %from, eth, "auto-armed leader from treasury drip");
    Ok(())
}

async fn watch_hopper(
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    to: Address,
    eth: f64,
) -> Result<()> {
    let snapshot = runtime.snapshot();
    let (via, inherit_mode) = match snapshot.senders.get(&from) {
        Some(leader) if leader.enabled => (from.to_string(), Some(leader.mode)),
        _ => ("drip".to_owned(), None),
    };
    store.upsert_hopper(to, &via, eth, inherit_mode).await?;
    store.record_hub_last_out(from, to, eth).await?;
    store
        .append_event(
            "drip",
            &format!("watch hopper {to} from {from} {eth:.2} ETH"),
        )
        .await?;
    runtime.reload_from_store(store).await?;
    tracing::info!(%to, %from, eth, "watching hopper from treasury drip");
    Ok(())
}

async fn reenable_drip_leader(
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    to: Address,
    eth: f64,
) -> Result<()> {
    let last_event = format!(
        "{} · {:.2} ETH",
        crate::types::LeaderSource::Drip.badge(),
        eth
    );
    if !store
        .reenable_drip_leader_metadata(to, from, eth, &last_event)
        .await?
    {
        anyhow::bail!("missing sender row for re-enable {to}");
    }
    store.set_sender_armed_at(to, chrono::Utc::now()).await?;
    store.record_hub_last_out(from, to, eth).await?;
    store
        .append_event(
            "drip",
            &format!("drip re-enabled {to} from {from} {eth:.2} ETH"),
        )
        .await?;
    runtime.reload_from_store(store).await?;
    tracing::info!(%to, %from, eth, "re-enabled drip leader");
    Ok(())
}

async fn arm_callback_leader(
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    to: Address,
    eth: f64,
) -> Result<()> {
    let sink_label = runtime
        .snapshot()
        .callback_sinks
        .get(&from)
        .map(|sink| sink.label.clone())
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| format!("{from:#}"));
    let cfg = SenderConfig {
        address: to,
        enabled: true,
        buy_weth: CALLBACK_BUY_WETH,
        gas_gwei: None,
        mode: ExitMode::Scalp,
        exit: exit_profile_for_mode(ExitMode::Scalp).expect("scalp preset"),
        source: LeaderSource::Callback,
        drip_from: Some(from),
        drip_eth: Some(eth),
        last_event: Some(format!("callback · {eth:.2} from {sink_label}")),
    };
    store
        .arm_sender_cutover(&cfg, None, chrono::Utc::now())
        .await?;
    store
        .append_event(
            "callback",
            &format!("callback armed {to} from {from} {eth:.2} ETH"),
        )
        .await?;
    runtime.reload_from_store(store).await?;
    tracing::info!(%to, %from, eth, "auto-armed leader from instant callback");
    Ok(())
}

async fn apply_callback_internal(
    cfg: &Config,
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    to: Address,
    value: alloy::primitives::U256,
    extra_sink: Option<Address>,
) -> Result<()> {
    let snap = runtime.snapshot();
    let mut sinks: Vec<Address> = snap
        .callback_sinks
        .values()
        .filter(|sink| sink.enabled)
        .map(|sink| sink.address)
        .collect();
    if let Some(extra) = extra_sink {
        if !sinks.iter().any(|sink| *sink == extra) {
            sinks.push(extra);
        }
    }
    if !snap.copy_callback || !snap.auto_arm_from_drips {
        return Ok(());
    }
    let dest = match snap.senders.get(&to) {
        Some(sender) if sender.enabled => DestStatus::EnabledLeader,
        Some(_) => DestStatus::DisabledLeader,
        None => DestStatus::Unknown,
    };
    let treasuries: Vec<Address> = snap.treasuries.values().map(|t| t.address).collect();
    if !callback_arm_candidate(from, to, value, &sinks, &treasuries, dest) {
        return Ok(());
    }
    let dest_is_contract = fail_open_is_contract(dest_check_bool(cfg, to, true).await);
    let dest_fresh = fail_open_is_fresh(dest_check_bool(cfg, to, false).await);
    match classify_callback(
        from,
        to,
        value,
        &sinks,
        &treasuries,
        dest,
        dest_is_contract,
        dest_fresh,
    ) {
        CallbackDecision::Arm { to, eth } => {
            arm_callback_leader(store, runtime, from, to, eth).await
        }
        CallbackDecision::Skip(_) => Ok(()),
    }
}

async fn dest_check_bool(cfg: &Config, to: Address, code: bool) -> Option<bool> {
    for _ in 0..2 {
        let fut = async {
            if code {
                code_is_contract(cfg, to).await
            } else {
                nonce_is_fresh(cfg, to).await
            }
        };
        match tokio::time::timeout(SINK_CODE_CHECK_TIMEOUT, fut).await {
            Ok(Ok(v)) => return Some(v),
            Ok(Err(error)) => {
                if code {
                    tracing::warn!(role = "cheap", method = "eth_getCode", %to, ?error, "callback code-check-failed");
                } else {
                    tracing::warn!(role = "cheap", method = "eth_getTransactionCount", %to, ?error, "callback nonce-check-failed");
                }
            }
            Err(_) => {
                if code {
                    tracing::warn!(role = "cheap", method = "eth_getCode", %to, "callback code-check-failed");
                } else {
                    tracing::warn!(role = "cheap", method = "eth_getTransactionCount", %to, "callback nonce-check-failed");
                }
            }
        }
    }
    None
}

async fn nonce_is_fresh(cfg: &Config, address: Address) -> Result<bool> {
    let Ok(rpc) = detect_cheap_rpc(cfg) else {
        return Ok(true);
    };
    let provider = cheap_http(rpc)?;
    tracing::debug!(role = "cheap", method = "eth_getTransactionCount", "rpc");
    let nonce = provider.get_transaction_count(address).await?;
    Ok(nonce == 0)
}

async fn resolve_callback_arm(
    cfg: &Config,
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    sink: Address,
    value: alloy::primitives::U256,
    tx_hash: B256,
    input: Bytes,
) -> Result<()> {
    if let Some(hops) = decode_leftover_batch(sink, input.as_ref()) {
        tracing::debug!(role = "feed", method = "callback_decode", %tx_hash, "rpc");
        return apply_resolved_callback_hops(cfg, store, runtime, from, sink, value, tx_hash, hops)
            .await;
    }
    let Some(rpc) = callback_rpc(cfg) else {
        return Ok(());
    };
    let started = Instant::now();
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match tx_block_number(rpc, tx_hash).await {
            Ok(Some(_)) => match trace_callback_hops(rpc, tx_hash).await {
                Ok(hops) => {
                    return apply_resolved_callback_hops(
                        cfg, store, runtime, from, sink, value, tx_hash, hops,
                    )
                    .await;
                }
                Err(error) => {
                    let message = error.to_string();
                    if !callback_trace_should_retry(attempt, started.elapsed(), &message) {
                        if is_rpc_capacity_error(&message) {
                            tracing::warn!(role = "trace", method = "callTracer", %sink, %tx_hash, "callback trace aborted: rpc capacity");
                        }
                        return Ok(());
                    }
                    tracing::debug!(role = "trace", method = "callTracer", ?error, %sink, %tx_hash, "callback trace failed");
                }
            },
            Ok(None) => {
                if !callback_trace_should_retry(attempt, started.elapsed(), "not indexed") {
                    tracing::debug!(role = "trace", method = "eth_getTransactionByHash", %sink, %tx_hash, "callback trace not ready in 8s");
                    return Ok(());
                }
            }
            Err(error) => {
                let message = error.to_string();
                if !callback_trace_should_retry(attempt, started.elapsed(), &message) {
                    if is_rpc_capacity_error(&message) {
                        tracing::warn!(role = "trace", method = "eth_getTransactionByHash", %sink, %tx_hash, "callback resolve aborted: rpc capacity");
                    }
                    return Ok(());
                }
                tracing::debug!(role = "trace", method = "eth_getTransactionByHash", ?error, %sink, %tx_hash, "callback tx lookup failed");
            }
        }
        let Some(delay) = callback_resolve_sleep(started.elapsed()) else {
            tracing::debug!(role = "trace", method = "callTracer", %sink, %tx_hash, "callback trace not ready in 8s");
            return Ok(());
        };
        tokio::time::sleep(delay).await;
    }
}

async fn apply_resolved_callback_hops(
    cfg: &Config,
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    sink: Address,
    value: alloy::primitives::U256,
    tx_hash: B256,
    hops: Vec<CallbackHop>,
) -> Result<()> {
    let known = runtime.callback_known_sinks();
    let candidate =
        discovered_callback_sink(from, Some(sink), value, &known, &callback_desk_banks());
    let persist = persist_discovered_sink(cfg, store, runtime, from, sink, value).await;
    if let Err(ref error) = persist {
        tracing::warn!(?error, %sink, %tx_hash, "callback sink persist failed");
    }
    let extra = callback_extra_after_persist(candidate, persist.as_ref().copied().map_err(|_| ()));
    for hop in hops {
        apply_callback_internal(cfg, store, runtime, hop.from, hop.to, hop.value, extra).await?;
    }
    if matches!(persist, Ok(SinkPersist::CheckFailed)) {
        if let Err(error) = persist_discovered_sink(cfg, store, runtime, from, sink, value).await {
            tracing::warn!(?error, %sink, %tx_hash, "callback sink persist retry failed");
        }
    }
    Ok(())
}

async fn persist_discovered_sink(
    cfg: &Config,
    store: &Store,
    runtime: &RuntimeState,
    from: Address,
    sink: Address,
    value: alloy::primitives::U256,
) -> Result<SinkPersist> {
    let known = runtime.callback_known_sinks();
    let banks = callback_desk_banks();
    let candidate = discovered_callback_sink(from, Some(sink), value, &known, &banks);
    let (dest_is_contract, dest_looks_like_leftover) = match tokio::time::timeout(
        SINK_CODE_CHECK_TIMEOUT,
        contract_code(cfg, sink),
    )
    .await
    {
        Ok(Ok(code)) => {
            let is_contract = !code.is_empty();
            let leftover = is_contract.then(|| looks_like_leftover_code(&code));
            (Some(is_contract), leftover)
        }
        Ok(Err(error)) => {
            tracing::warn!(role = "cheap", method = "eth_getCode", %sink, ?error, "callback sink code-check-failed");
            (None, None)
        }
        Err(_) => {
            tracing::warn!(role = "cheap", method = "eth_getCode", %sink, "callback sink code-check-failed");
            (None, None)
        }
    };
    let Some(discovered) = should_upsert_discovered_sink(
        from,
        Some(sink),
        value,
        &known,
        &banks,
        dest_is_contract,
        dest_looks_like_leftover,
    ) else {
        return Ok(match (candidate, dest_is_contract) {
            (Some(_), Some(false)) => SinkPersist::NotContract,
            (Some(_), None) => SinkPersist::CheckFailed,
            _ => SinkPersist::Skipped,
        });
    };
    let hex = format!("{discovered:#x}");
    let label = hex.get(2..10).unwrap_or(&hex).to_string();
    store
        .upsert_callback_sink(&CallbackSink {
            address: discovered,
            enabled: true,
            label,
        })
        .await?;
    runtime.reload_from_store(store).await?;
    tracing::info!(%discovered, "discovered instant leftover sink");
    Ok(SinkPersist::Written)
}

fn callback_rpc(cfg: &Config) -> Option<&str> {
    trace_rpc_url(cfg)
}

fn detect_cheap_rpc(cfg: &Config) -> Result<&str> {
    cheap_rpc_url(cfg)
}

async fn tx_block_number(rpc: &str, tx_hash: B256) -> Result<Option<u64>> {
    let provider = ProviderBuilder::new().on_http(rpc.parse().context("callback tx rpc")?);
    tracing::debug!(role = "trace", method = "eth_getTransactionByHash", "rpc");
    let tx = provider.get_transaction_by_hash(tx_hash).await?;
    Ok(tx.and_then(|tx| tx.block_number))
}

async fn trace_callback_hops(rpc: &str, tx_hash: B256) -> Result<Vec<CallbackHop>> {
    let provider = ProviderBuilder::new().on_http(rpc.parse().context("callback trace rpc")?);
    let params = serde_json::json!([
        format!("{tx_hash:#x}"),
        { "tracer": "callTracer", "timeout": "8s" }
    ]);
    tracing::debug!(role = "trace", method = "callTracer", "rpc");
    let result: serde_json::Value = provider
        .raw_request("debug_traceTransaction".into(), params)
        .await
        .context("debug_traceTransaction")?;
    Ok(parse_call_tracer(&result))
}

async fn contract_code(cfg: &Config, address: Address) -> Result<Vec<u8>> {
    let Ok(rpc) = detect_cheap_rpc(cfg) else {
        EMPTY_CODE_RPC_URL_LOG.call_once(|| {
            tracing::warn!(
                role = "cheap",
                method = "eth_getCode",
                "code-check rpc url empty; treating recipients as EOAs"
            );
        });
        return Ok(vec![]);
    };

    let provider = cheap_http(rpc)?;
    tracing::debug!(role = "cheap", method = "eth_getCode", "rpc");
    let code = provider.get_code_at(address).await?;
    Ok(code.to_vec())
}

async fn code_is_contract(cfg: &Config, address: Address) -> Result<bool> {
    Ok(!contract_code(cfg, address).await?.is_empty())
}

async fn run_rpc_fallback_forever(
    cfg: Config,
    runtime: RuntimeState,
    store: Store,
    dedup: Arc<AttemptDedup>,
    traces: TraceDedup,
    out: mpsc::Sender<CopyEvent>,
) -> Result<()> {
    let rpc = detect_cheap_rpc(&cfg)
        .context("no RPC for fallback")?
        .to_owned();
    let provider = cheap_http(&rpc)?;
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
                    let from = tx.from;
                    let watch = runtime.watch_set();
                    let sinks: Vec<Address> = runtime.callback_sink_set().into_iter().collect();
                    let banks = callback_desk_banks();
                    if !watch.contains(&from)
                        && !should_keep_callback_tx(from, tx.to, tx.value, &sinks, &banks)
                    {
                        continue;
                    }
                    let feed = FeedTx {
                        tx_hash: tx.hash,
                        from,
                        to: tx.to,
                        input: tx.input.clone(),
                        value: tx.value,
                    };
                    handle_tx(
                        &cfg,
                        &runtime,
                        &store,
                        &dedup,
                        &traces,
                        DetectSource::Rpc,
                        feed,
                        &out,
                    )
                    .await;
                }
            }
            cursor = cursor.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::{router, weth};
    use crate::feed::FeedTx;
    use crate::store::{Store, StoredGlobals};
    use crate::types::{
        default_exit_profile, exit_profile_for_mode, ExitMode, GlobalDefaults, LeaderSource,
        SenderConfig,
    };
    use alloy::primitives::{Bytes, B256, U256};
    use tempfile::NamedTempFile;
    use tokio::sync::mpsc;

    #[test]
    fn inherited_buy_weth_uses_parent_or_header() {
        let parent = format!("{:#x}", addr(0x29));
        assert!((inherited_buy_weth(&parent, Some(0.01), 0.016) - 0.01).abs() < 1e-12);
        assert!((inherited_buy_weth("drip", Some(0.01), 0.016) - 0.016).abs() < 1e-12);
        assert!((inherited_buy_weth(&parent, None, 0.016) - 0.016).abs() < 1e-12);
        assert!((inherited_buy_weth(&parent, Some(0.0), 0.016) - 0.016).abs() < 1e-12);
    }

    #[test]
    fn watch_set_helper_compiles_with_copy_decode() {
        let input = Bytes::from(hex::decode("04e45aaf").unwrap());
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::ZERO,
            to: Some(router()),
            input,
            value: U256::ZERO,
        };
        assert!(looks_like_fat_copy(&tx, weth(), router()).is_none());
    }

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    fn test_cfg() -> Config {
        Config {
            database_url: "sqlite://unused.db".to_owned(),
            sequencer_feed_ws: String::new(),
            alchemy_ws: String::new(),
            alchemy_rpc: String::new(),
            alchemy_exec: String::new(),
            public_rpc: String::new(),
            sequencer_rpc: String::new(),
            hot_wallet_key: String::new(),
            hot_wallet_keys: Vec::new(),
            router: router(),
            weth: weth(),
            v3_factory: Address::ZERO,
            server_bind: "127.0.0.1:0".to_owned(),
            admin_token: String::new(),
        }
    }

    #[tokio::test]
    async fn arm_drip_leader_defaults_to_hybrid() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let to = addr(8);
        let from = crate::detect::spinner();

        arm_drip_leader(&store, &runtime, from, to, 4.0)
            .await
            .unwrap();

        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == to)
            .expect("drip leader");
        assert_eq!(sender.mode, ExitMode::Hybrid);
        assert_eq!(
            sender.exit,
            exit_profile_for_mode(ExitMode::Hybrid).unwrap()
        );
        assert_eq!(sender.exit.max_hold_secs, Some(240));
        assert_eq!(sender.source, LeaderSource::Drip);
    }

    #[tokio::test]
    async fn handle_tx_reenables_disabled_drip_leader() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let to = addr(7);
        let stale_at = chrono::Utc::now() - chrono::Duration::hours(49);
        store
            .upsert_sender(&SenderConfig {
                address: to,
                enabled: false,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: default_exit_profile(),
                source: LeaderSource::Drip,
                drip_from: Some(crate::detect::spinner()),
                drip_eth: Some(4.0),
                last_event: Some("drip · 4.00 ETH".to_owned()),
            })
            .await
            .unwrap();
        store.set_sender_armed_at(to, stale_at).await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);
        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults {
                    buy_weth: 0.05,
                    ..GlobalDefaults::default()
                },
            })
            .await
            .unwrap();
        runtime.reload_from_store(&store).await.unwrap();

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([7; 32]),
                from: crate::detect::spinner(),
                to: Some(to),
                input: Bytes::new(),
                value: U256::from(5_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                runtime.reload_from_store(&store).await.unwrap();
                if runtime
                    .snapshot()
                    .senders
                    .get(&to)
                    .is_some_and(|sender| sender.enabled)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("disabled drip leader should be re-enabled");

        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == to)
            .unwrap();
        assert!(sender.enabled);
        assert_eq!(sender.mode, ExitMode::Scalp);
        assert!((sender.buy_weth - 0.01).abs() < 1e-12);
        assert_eq!(
            store
                .disable_stale_drip_leaders(chrono::Utc::now())
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn hopper_arm_inherits_scalp_and_disables_parent() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let parent = addr(0x29);
        let hopper = addr(0x87);
        let child = addr(0x75);
        store
            .upsert_sender(&SenderConfig {
                address: parent,
                enabled: true,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: LeaderSource::Manual,
                drip_from: None,
                drip_eth: None,
                last_event: None,
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);
        let dedup = AttemptDedup::new();

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &dedup,
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x29; 32]),
                from: parent,
                to: Some(hopper),
                input: Bytes::new(),
                value: U256::from(8_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                runtime.reload_from_store(&store).await.unwrap();
                if runtime.snapshot().hoppers.contains(&hopper) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("leftover should register hopper");

        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults {
                    buy_weth: 0.016,
                    ..GlobalDefaults::default()
                },
            })
            .await
            .unwrap();
        runtime.reload_from_store(&store).await.unwrap();

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &dedup,
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x75; 32]),
                from: hopper,
                to: Some(child),
                input: Bytes::new(),
                value: U256::from(4_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                runtime.reload_from_store(&store).await.unwrap();
                let child_sender = runtime.snapshot().senders.get(&child).cloned();
                let parent_sender = runtime.snapshot().senders.get(&parent).cloned();
                if child_sender.is_some() && parent_sender.is_some_and(|sender| !sender.enabled) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("hopper out should arm child and disable parent");

        let parent_sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == parent)
            .unwrap();
        let child_sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == child)
            .unwrap();
        assert!(!parent_sender.enabled);
        assert_eq!(parent_sender.mode, ExitMode::Scalp);
        assert!(child_sender.enabled);
        assert_eq!(child_sender.mode, ExitMode::Scalp);
        assert!((child_sender.buy_weth - 0.01).abs() < 1e-12);
    }

    #[tokio::test]
    async fn same_address_rearm_does_not_disable_parent() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let parent = addr(0x15);
        let hopper = addr(0x44);
        store
            .upsert_sender(&SenderConfig {
                address: parent,
                enabled: false,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: LeaderSource::Drip,
                drip_from: Some(crate::detect::spinner()),
                drip_eth: Some(4.0),
                last_event: Some("drip · 4.00 ETH".to_owned()),
            })
            .await
            .unwrap();
        store
            .upsert_hopper(hopper, &parent.to_string(), 8.0, None)
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x15; 32]),
                from: hopper,
                to: Some(parent),
                input: Bytes::new(),
                value: U256::from(4_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                runtime.reload_from_store(&store).await.unwrap();
                if runtime
                    .snapshot()
                    .senders
                    .get(&parent)
                    .is_some_and(|sender| sender.enabled)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("same-address hopper out should re-enable parent");

        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == parent)
            .unwrap();
        assert!(sender.enabled);
        assert_eq!(sender.mode, ExitMode::Scalp);
    }

    #[tokio::test]
    async fn handle_tx_refreshes_enabled_leader_inbound_metadata() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let to = addr(0x55);
        store
            .upsert_sender(&SenderConfig {
                address: to,
                enabled: true,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: LeaderSource::Manual,
                drip_from: None,
                drip_eth: None,
                last_event: Some("old".to_owned()),
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x55; 32]),
                from: crate::detect::spinner(),
                to: Some(to),
                input: Bytes::new(),
                value: U256::from(5_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let sender = store
                    .list_senders()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|sender| sender.address == to)
                    .unwrap();
                let treasury = store
                    .list_treasuries()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|treasury| treasury.address == crate::detect::spinner())
                    .unwrap();
                if sender.last_event.as_deref() == Some("drip · 5.00 ETH")
                    && sender.drip_from == Some(crate::detect::spinner())
                    && sender.drip_eth == Some(5.0)
                    && treasury.last_out_to == Some(to)
                    && treasury.last_out_eth == Some(5.0)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("enabled leader should refresh inbound metadata");

        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == to)
            .unwrap();
        assert!(sender.enabled);
        assert_eq!(sender.source, LeaderSource::Manual);
        assert_eq!(sender.mode, ExitMode::Scalp);
        assert_eq!(sender.exit, exit_profile_for_mode(ExitMode::Scalp).unwrap());
    }

    #[tokio::test]
    async fn leader_leftover_watches_hopper_not_leader() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let leader = addr(3);
        let bag = addr(4);
        store
            .upsert_sender(&SenderConfig {
                address: leader,
                enabled: true,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: ExitMode::Hybrid,
                exit: default_exit_profile(),
                source: LeaderSource::Manual,
                drip_from: None,
                drip_eth: None,
                last_event: None,
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([4; 32]),
                from: leader,
                to: Some(bag),
                input: Bytes::new(),
                value: U256::from(6_570_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                runtime.reload_from_store(&store).await.unwrap();
                if runtime.snapshot().hoppers.contains(&bag) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("leader leftover should watch dest as hopper");

        assert!(!runtime.snapshot().senders.contains_key(&bag));
    }

    #[tokio::test]
    async fn ecb429_spray_records_last_out_without_arming() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let dest = addr(9);
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([9; 32]),
                from: crate::detect::ecb429(),
                to: Some(dest),
                input: Bytes::new(),
                value: U256::from(1_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let rows = store.list_treasuries().await.unwrap();
                if rows
                    .iter()
                    .any(|t| t.address == crate::detect::ecb429() && t.last_out_to == Some(dest))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("spray last_out should persist");

        runtime.reload_from_store(&store).await.unwrap();
        assert!(!runtime.snapshot().senders.contains_key(&dest));
        assert!(!runtime.snapshot().hoppers.contains(&dest));
    }

    #[tokio::test]
    async fn arm_callback_leader_forces_scalp_and_small_size() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let to = addr_str("0x1f944eeb6ec3ec869959f389cecb69301e20f7ed");
        let from = crate::detect::sink_323ebaf1();

        arm_callback_leader(&store, &runtime, from, to, 9.0)
            .await
            .unwrap();

        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == to)
            .expect("callback leader");
        assert_eq!(sender.source, LeaderSource::Callback);
        assert_eq!(sender.mode, ExitMode::Scalp);
        assert!((sender.buy_weth - CALLBACK_BUY_WETH).abs() < 1e-12);
        assert!(sender.enabled);
        assert!(sender
            .last_event
            .as_deref()
            .unwrap()
            .starts_with("callback · 9.00"));
    }

    #[tokio::test]
    async fn handle_tx_disables_callback_leader_on_sink_drain() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let leader = addr_str("0x258c7a333a4c780c98c52073a890ca07a314874d");
        let sink = crate::detect::sink_323ebaf1();
        store
            .upsert_sender(&SenderConfig {
                address: leader,
                enabled: true,
                buy_weth: CALLBACK_BUY_WETH,
                gas_gwei: None,
                mode: ExitMode::Hybrid,
                exit: exit_profile_for_mode(ExitMode::Hybrid).unwrap(),
                source: LeaderSource::Callback,
                drip_from: Some(sink),
                drip_eth: Some(9.0),
                last_event: Some("callback · 9.00 from 323ebaf1".to_owned()),
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x21; 32]),
                from: leader,
                to: Some(sink),
                input: Bytes::new(),
                value: U256::from(21_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == leader)
            .unwrap();
        assert!(!sender.enabled);
        assert_eq!(sender.source, LeaderSource::Callback);
        assert_eq!(sender.last_event.as_deref(), Some("callback drain · 21.00"));
        assert!(!store
            .list_senders()
            .await
            .unwrap()
            .iter()
            .any(|s| s.address == crate::detect::c0e40_desk()));
        assert!(store.get_hopper(sink).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn handle_tx_copies_eis_from_callback_leader() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let leader = addr_str("0x1f944eeb6ec3ec869959f389cecb69301e20f7ed");
        store
            .upsert_sender(&SenderConfig {
                address: leader,
                enabled: true,
                buy_weth: CALLBACK_BUY_WETH,
                gas_gwei: None,
                mode: ExitMode::Hybrid,
                exit: exit_profile_for_mode(ExitMode::Hybrid).unwrap(),
                source: LeaderSource::Callback,
                drip_from: Some(crate::detect::sink_323ebaf1()),
                drip_eth: Some(9.0),
                last_event: Some("callback · 9.00 from 323ebaf1".to_owned()),
            })
            .await
            .unwrap();
        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults::default(),
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, mut out_rx) = mpsc::channel(1);
        let input = Bytes::from(hex::decode("04e45aaf0000000000000000000000000bd7d308f8e1639fab988df18a8011f41eacad730000000000000000000000005f05c15877ce1968e8be1b9af4516363332ed37a0000000000000000000000000000000000000000000000000000000000002710000000000000000000000000f2081e1d5e657d63f913f2dfea597a348d4ac23900000000000000000000000000000000000000000000000033590a6584f20000000000000000000000000000000000000000000001a69e244ff21d8292c545f60000000000000000000000000000000000000000000000000000000000000000").unwrap());

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x32; 32]),
                from: leader,
                to: Some(router()),
                input,
                value: U256::from(3_200_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;

        let event = out_rx.try_recv().expect("copy event");
        assert_eq!(event.signal.leader, leader);
    }

    fn eis_input() -> Bytes {
        Bytes::from(hex::decode("04e45aaf0000000000000000000000000bd7d308f8e1639fab988df18a8011f41eacad730000000000000000000000005f05c15877ce1968e8be1b9af4516363332ed37a0000000000000000000000000000000000000000000000000000000000002710000000000000000000000000f2081e1d5e657d63f913f2dfea597a348d4ac23900000000000000000000000000000000000000000000000033590a6584f20000000000000000000000000000000000000000000001a69e244ff21d8292c545f60000000000000000000000000000000000000000000000000000000000000000").unwrap())
    }

    async fn primed_copy_leader(
        source: LeaderSource,
    ) -> (NamedTempFile, Store, RuntimeState, Address) {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let leader = addr_str("0x1f944eeb6ec3ec869959f389cecb69301e20f7ed");
        store
            .upsert_sender(&SenderConfig {
                address: leader,
                enabled: true,
                buy_weth: CALLBACK_BUY_WETH,
                gas_gwei: None,
                mode: ExitMode::Hybrid,
                exit: exit_profile_for_mode(ExitMode::Hybrid).unwrap(),
                source,
                drip_from: Some(crate::detect::sink_323ebaf1()),
                drip_eth: Some(9.0),
                last_event: Some("callback · 9.00 from 323ebaf1".to_owned()),
            })
            .await
            .unwrap();
        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults::default(),
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        (db, store, runtime, leader)
    }

    #[tokio::test]
    async fn handle_tx_copies_one_ninety_eis_from_callback_leader() {
        let (_db, store, runtime, leader) = primed_copy_leader(LeaderSource::Callback).await;
        let (out_tx, mut out_rx) = mpsc::channel(1);
        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x91; 32]),
                from: leader,
                to: Some(router()),
                input: eis_input(),
                value: U256::from(1_900_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;
        let event = out_rx.try_recv().expect("copy event");
        assert_eq!(event.signal.leader, leader);
        assert_eq!(
            event.signal.amount_in,
            U256::from(1_900_000_000_000_000_000u128)
        );
    }

    #[tokio::test]
    async fn handle_tx_skips_callback_one_eighty_nine() {
        let (_db, store, runtime, leader) = primed_copy_leader(LeaderSource::Callback).await;
        let (out_tx, mut out_rx) = mpsc::channel(1);
        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x92; 32]),
                from: leader,
                to: Some(router()),
                input: eis_input(),
                value: U256::from(1_890_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;
        assert!(out_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn handle_tx_skips_drip_one_ninety() {
        let (_db, store, runtime, leader) = primed_copy_leader(LeaderSource::Drip).await;
        let (out_tx, mut out_rx) = mpsc::channel(1);
        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x93; 32]),
                from: leader,
                to: Some(router()),
                input: eis_input(),
                value: U256::from(1_900_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;
        assert!(out_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn handle_tx_callback_leftover_does_not_watch_hopper() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let leader = addr_str("0x258c7a333a4c780c98c52073a890ca07a314874d");
        let bag = addr(0x44);
        store
            .upsert_sender(&SenderConfig {
                address: leader,
                enabled: true,
                buy_weth: CALLBACK_BUY_WETH,
                gas_gwei: None,
                mode: ExitMode::Hybrid,
                exit: exit_profile_for_mode(ExitMode::Hybrid).unwrap(),
                source: LeaderSource::Callback,
                drip_from: Some(crate::detect::sink_323ebaf1()),
                drip_eth: Some(9.0),
                last_event: Some("callback · 9.00 from 323ebaf1".to_owned()),
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x44; 32]),
                from: leader,
                to: Some(bag),
                input: Bytes::new(),
                value: U256::from(5_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert!(store.get_hopper(bag).await.unwrap().is_none());
        assert!(!store
            .list_senders()
            .await
            .unwrap()
            .iter()
            .any(|sender| sender.address == bag));
    }

    #[tokio::test]
    async fn handle_tx_does_not_reenable_disabled_callback_as_drip() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let leader = addr_str("0x1f944eeb6ec3ec869959f389cecb69301e20f7ed");
        store
            .upsert_sender(&SenderConfig {
                address: leader,
                enabled: false,
                buy_weth: CALLBACK_BUY_WETH,
                gas_gwei: None,
                mode: ExitMode::Hybrid,
                exit: exit_profile_for_mode(ExitMode::Hybrid).unwrap(),
                source: LeaderSource::Callback,
                drip_from: Some(crate::detect::sink_323ebaf1()),
                drip_eth: Some(9.0),
                last_event: Some("callback drain · 21.00".to_owned()),
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x51; 32]),
                from: crate::detect::spinner(),
                to: Some(leader),
                input: Bytes::new(),
                value: U256::from(5_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;

        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == leader)
            .unwrap();
        assert!(!sender.enabled);
        assert_eq!(sender.source, LeaderSource::Callback);
        assert_eq!(sender.last_event.as_deref(), Some("callback drain · 21.00"));
    }

    #[tokio::test]
    async fn handle_tx_does_not_reenable_drip_when_leftover_rail_off() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let to = addr(7);
        store
            .upsert_sender(&SenderConfig {
                address: to,
                enabled: false,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: default_exit_profile(),
                source: LeaderSource::Drip,
                drip_from: Some(crate::detect::spinner()),
                drip_eth: Some(4.0),
                last_event: Some("drip · 4.00 ETH".to_owned()),
            })
            .await
            .unwrap();
        store.set_copy_leftover(false).await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let (out_tx, _out_rx) = mpsc::channel(1);

        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([7; 32]),
                from: crate::detect::spinner(),
                to: Some(to),
                input: Bytes::new(),
                value: U256::from(5_000_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;

        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == to)
            .unwrap();
        assert!(!sender.enabled);
        assert_eq!(sender.last_event.as_deref(), Some("drip · 4.00 ETH"));
    }

    #[tokio::test]
    async fn apply_callback_internal_skips_when_callback_rail_off() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.seed_callback_sinks().await.unwrap();
        store.set_copy_callback(false).await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let to = addr(0xab);
        apply_callback_internal(
            &test_cfg(),
            &store,
            &runtime,
            crate::detect::sink_323ebaf1(),
            to,
            U256::from(6_000_000_000_000_000_000u128),
            None,
        )
        .await
        .unwrap();
        assert!(store
            .list_senders()
            .await
            .unwrap()
            .iter()
            .all(|sender| sender.address != to));
    }

    #[tokio::test]
    async fn handle_tx_skips_callback_copy_when_callback_rail_off() {
        let (_db, store, runtime, leader) = primed_copy_leader(LeaderSource::Callback).await;
        store.set_copy_callback(false).await.unwrap();
        runtime.reload_from_store(&store).await.unwrap();
        let (out_tx, mut out_rx) = mpsc::channel(1);
        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x32; 32]),
                from: leader,
                to: Some(router()),
                input: eis_input(),
                value: U256::from(3_200_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;
        assert!(out_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn handle_tx_still_copies_callback_when_leftover_rail_off() {
        let (_db, store, runtime, leader) = primed_copy_leader(LeaderSource::Callback).await;
        store.set_copy_leftover(false).await.unwrap();
        runtime.reload_from_store(&store).await.unwrap();
        let (out_tx, mut out_rx) = mpsc::channel(1);
        handle_tx(
            &test_cfg(),
            &runtime,
            &store,
            &AttemptDedup::new(),
            &TraceDedup::new(),
            DetectSource::Rpc,
            FeedTx {
                tx_hash: B256::from([0x33; 32]),
                from: leader,
                to: Some(router()),
                input: eis_input(),
                value: U256::from(3_200_000_000_000_000_000u128),
            },
            &out_tx,
        )
        .await;
        let event = out_rx.try_recv().expect("copy event");
        assert_eq!(event.signal.leader, leader);
    }

    fn addr_str(s: &str) -> Address {
        s.parse().unwrap()
    }

    #[test]
    fn callback_rpc_is_trace_only() {
        let mut cfg = test_cfg();
        cfg.public_rpc = "https://public.example/rpc".to_owned();
        cfg.alchemy_exec = "https://exec.example/rpc".to_owned();
        assert!(callback_rpc(&cfg).is_none());
        cfg.alchemy_rpc = "https://trace.example/rpc".to_owned();
        assert_eq!(callback_rpc(&cfg), Some("https://trace.example/rpc"));
    }

    #[test]
    fn detect_cheap_rpc_prefers_public() {
        let mut cfg = test_cfg();
        cfg.public_rpc = "https://public.example/rpc".to_owned();
        cfg.alchemy_rpc = "https://trace.example/rpc".to_owned();
        cfg.alchemy_exec = "https://exec.example/rpc".to_owned();
        assert_eq!(
            detect_cheap_rpc(&cfg).unwrap(),
            "https://public.example/rpc"
        );
    }

    #[test]
    fn dest_and_fallback_cheap_clients_use_browser_ua() {
        let src = include_str!("watcher.rs");
        let nonce = src
            .split("async fn nonce_is_fresh")
            .nth(1)
            .unwrap()
            .split("async fn resolve_callback_arm")
            .next()
            .unwrap();
        assert!(
            nonce.contains("cheap_http("),
            "nonce_is_fresh must use cheap_http so Robinhood public gets User-Agent"
        );
        assert!(
            !nonce.contains("ProviderBuilder::new().on_http"),
            "nonce_is_fresh must not use a stock HTTP client"
        );

        let code = src
            .split("async fn contract_code")
            .nth(1)
            .unwrap()
            .split("async fn code_is_contract")
            .next()
            .unwrap();
        assert!(
            code.contains("cheap_http("),
            "contract_code must use cheap_http so Robinhood public gets User-Agent"
        );
        assert!(
            !code.contains("ProviderBuilder::new().on_http"),
            "contract_code must not use a stock HTTP client"
        );

        let fallback = src
            .split("async fn run_rpc_fallback_forever")
            .nth(1)
            .unwrap()
            .split("mod tests")
            .next()
            .unwrap();
        assert!(
            fallback.contains("cheap_http("),
            "run_rpc_fallback_forever must use cheap_http so Robinhood public gets User-Agent"
        );
        assert!(
            !fallback.contains("ProviderBuilder::new().on_http"),
            "run_rpc_fallback_forever must not use a stock HTTP client"
        );
    }

    #[test]
    fn hopper_drip_helpers_do_not_decode_or_trace() {
        let src = include_str!("watcher.rs");
        let apply = src.find("async fn apply_drip").expect("apply_drip");
        let arm_cb = src
            .find("async fn arm_callback_leader")
            .expect("arm_callback");
        let drip = &src[apply..arm_cb];
        assert!(!drip.contains("decode_leftover_batch"));
        assert!(!drip.contains("trace_callback_hops"));
        assert!(!drip.contains("callback_rpc"));
    }

    #[test]
    fn persist_error_keeps_extra_for_same_tx_classify() {
        let leftover = addr_str("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        assert_eq!(
            callback_extra_after_persist(Some(leftover), Err(())),
            Some(leftover)
        );
        assert_eq!(
            callback_extra_after_persist(Some(leftover), Ok(SinkPersist::Written)),
            Some(leftover)
        );
        assert_eq!(
            callback_extra_after_persist(Some(leftover), Ok(SinkPersist::CheckFailed)),
            Some(leftover)
        );
        assert_eq!(
            callback_extra_after_persist(Some(leftover), Ok(SinkPersist::NotContract)),
            None
        );
        assert_eq!(
            callback_extra_after_persist(Some(leftover), Ok(SinkPersist::Skipped)),
            None
        );
    }

    #[tokio::test]
    async fn persist_empty_rpc_does_not_insert_eoa_as_sink() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let eoa = addr_str("0x47be5805fa017961914305c64aedfff9b6fa1783");
        let before = store.list_callback_sinks().await.unwrap().len();

        let outcome = persist_discovered_sink(
            &test_cfg(),
            &store,
            &runtime,
            crate::detect::c0e40_desk(),
            eoa,
            U256::from(9_240_000_000_000_000_000u128),
        )
        .await
        .unwrap();

        assert_eq!(outcome, SinkPersist::NotContract);
        assert_eq!(store.list_callback_sinks().await.unwrap().len(), before);
        assert!(store
            .list_callback_sinks()
            .await
            .unwrap()
            .iter()
            .all(|sink| sink.address != eoa));
    }

    #[tokio::test]
    async fn persist_does_not_reenable_disabled_sink() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let leftover = addr_str("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        store
            .upsert_callback_sink(&CallbackSink {
                address: leftover,
                enabled: false,
                label: "14a3f4c7".to_owned(),
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!(!runtime.callback_sink_set().contains(&leftover));
        assert!(runtime.callback_known_sinks().contains(&leftover));
        assert_eq!(
            discovered_callback_sink(
                crate::detect::c0e40_desk(),
                Some(leftover),
                U256::from(9_240_000_000_000_000_000u128),
                &runtime.callback_known_sinks(),
                &callback_desk_banks(),
            ),
            None
        );

        persist_discovered_sink(
            &test_cfg(),
            &store,
            &runtime,
            crate::detect::c0e40_desk(),
            leftover,
            U256::from(9_240_000_000_000_000_000u128),
        )
        .await
        .unwrap();

        let row = store
            .list_callback_sinks()
            .await
            .unwrap()
            .into_iter()
            .find(|sink| sink.address == leftover)
            .expect("disabled leftover row");
        assert!(!row.enabled);
    }
}
