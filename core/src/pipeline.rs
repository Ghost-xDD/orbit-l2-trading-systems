//! End-to-end per-launch pipeline: run the full safety gate, persist and
//! broadcast the verdict, and (for survivors) run a timed scoring window.

use crate::{
    chain,
    config::Config,
    control::{ControlState, ExecMode},
    detector,
    execution::{exposure_snapshot_for, ManagerCommand, ManagerRegistry},
    funding::{FundingRequest, FundingResult},
    metrics::MetricsAccumulator,
    safety::{
        self,
        liquidity::{LiquidityCheck, LiquidityConfig},
        simulate::{simulate_round_trip, SimParams},
    },
    scoring,
    store::Store,
    types::{TokenLaunch, Verdict},
    watcher,
};
use alloy::primitives::Address;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

/// Extra attempts (beyond the first) for a transient RPC failure before
/// giving up. Brief pauses (1s, 2s), not the outcome-tracker's 10s+ budget:
/// the gate runs on the launch's critical path, and the network blips this
/// targets (~3-5/hour, per `docs/TOFIX.md`) typically clear in well under a
/// second.
const RPC_RETRY_ATTEMPTS: u32 = 2;

/// Fetch bytecode + liquidity via RPC and evaluate the full safety gate,
/// running the revm simulation only when liquidity/structure are already
/// known-good (see `safety::pre_sim_check` for why: simulating a buy against
/// near-empty reserves is wasteful and can mislabel a merely-early token as a
/// honeypot). No sleeps — directly testable. Returns the `GateOutcome`,
/// which may be `Pending` rather than a terminal pass/reject.
///
/// `pinned_supply_pct`: on this chain `pool_token_supply_pct` only ever
/// *decreases* after launch (every buy pulls tokens out of the pool), so
/// re-reading it on a re-gate would penalize a token for having been bought
/// — the exact thing that got it re-gated in the first place. Pass the
/// value captured at the *first* gate call (within ~1-2s of `PoolCreated`,
/// effectively launch time) to pin it through any later re-gate; pass `None`
/// only for that first call, where there is nothing yet to pin.
pub async fn run_gate(
    rpc_url: &str,
    cfg: &Config,
    launch: &TokenLaunch,
    pinned_supply_pct: Option<u8>,
) -> anyhow::Result<safety::GateOutcome> {
    let token: Address = launch.token_address.parse()?;
    let pool: Address = launch.pool_address.parse()?;
    let weth: Address = detector::WETH.parse()?;

    // 1. Runtime bytecode of the token (for the dangerous-selector screen).
    let runtime_bytecode = chain::get_code(rpc_url, token).await?;

    // 2. Liquidity snapshot: pool WETH balance (always fresh — this is
    //    exactly what SHOULD change between gate calls) and pool token
    //    supply % (pinned to launch time when available; see doc comment).
    let pool_weth_wei = chain::pool_weth_balance(rpc_url, weth, pool).await?;
    let pool_token_supply_pct = match pinned_supply_pct {
        Some(pct) => pct,
        None => chain::pool_token_supply_pct(rpc_url, token, pool).await?,
    };
    let liquidity = LiquidityCheck {
        pool_weth_wei,
        pool_token_supply_pct,
        // Phase 2: real LP-holder/deployer analysis. Uniswap V3 LP positions are
        // NFTs; reliably attributing the LP to the deployer EOA (and checking a
        // lock) is deferred. `false` is a safe default that does NOT reject on
        // this ground — the revm sim remains authoritative on sellability.
        lp_holder_is_eoa_deployer: false,
    };
    let liq_cfg = LiquidityConfig {
        min_liq_wei: cfg.min_liq_wei,
        min_pool_supply_pct: cfg.min_pool_supply_pct,
    };

    // 3. Bytecode + liquidity/structure are already fully known from the RPC
    //    reads above — decide on them before paying for a simulation.
    if let Some(outcome) = safety::pre_sim_check(
        &launch.token_address,
        &runtime_bytecode,
        &liquidity,
        &liq_cfg,
    ) {
        return Ok(outcome);
    }

    // 4. revm honeypot simulation. Map Ok(out) -> Some(haircut_bps) (a failed
    //    leg — buy/transfer/sell revert, or an actual honeypot — is already
    //    encoded as u64::MAX by `simulate_round_trip`, so that's a genuine
    //    detection, not an error). An RPC/execution `Err` here means the sim
    //    never ran at all (e.g. an Alchemy HTTP timeout/reset while forking
    //    state) — that's transient, not a finding about the token, so retry a
    //    couple of times before falling back to "failing closed" for real.
    let sim_params = || SimParams {
        rpc_url: rpc_url.to_string(),
        pool,
        token,
        weth,
        weth_is_token0: launch.weth_is_token0,
        weth_in_wei: cfg.scout_size_wei,
    };
    let mut sim = simulate_round_trip(sim_params()).await;
    for attempt in 1..=RPC_RETRY_ATTEMPTS {
        let Err(e) = &sim else { break };
        tracing::warn!(
            token = %launch.token_address, attempt, ?e,
            "honeypot simulation errored (transient RPC failure, not a detected honeypot); retrying"
        );
        tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
        sim = simulate_round_trip(sim_params()).await;
    }
    let sim_haircut_bps = match sim {
        Ok(out) => Some(out.haircut_bps),
        Err(e) => {
            tracing::warn!(token = %launch.token_address, ?e, "honeypot simulation still erroring after retries; failing closed");
            None
        }
    };

    Ok(safety::finalize_with_sim(
        &launch.token_address,
        sim_haircut_bps,
        cfg.max_haircut_bps,
        Some(pool_token_supply_pct),
    ))
}

/// Persist + broadcast a terminal verdict. Shared by every place `run` can
/// end up with a final pass/reject (immediate, or after the pending-liquidity
/// watcher resolves).
async fn persist_and_broadcast(
    store: &Store,
    events: &broadcast::Sender<String>,
    verdict: &Verdict,
) {
    if let Err(e) = store.insert_verdict(verdict).await {
        tracing::warn!(token = %verdict.token_address, ?e, "failed to persist verdict");
    }
    if let Ok(json) = serde_json::to_string(verdict) {
        let _ = events.send(json);
    }
}

/// Handle a `GateOutcome::Pending` launch: watch its live swaps for the
/// liquidity floor to be crossed (see `watcher::watch_for_liquidity`), then
/// re-run the FULL gate — including a real simulation — so a token that
/// merely waits for liquidity before revealing itself as a honeypot still
/// gets caught, rather than being nodded through just because it crossed a
/// WETH threshold. `pool_supply_pct_at_gate` is the allocation measured on
/// the *first* gate call (effectively launch time) and is pinned through the
/// re-gate below — see `run_gate`'s doc comment for why re-reading it live
/// would be wrong. Returns `Some(verdict)` for the caller to continue with
/// (score if passed); returns `None` if a terminal verdict was already
/// persisted+broadcast here (timeout, no WS to watch with, or re-gate reject).
async fn handle_pending(
    store: &Store,
    events: &broadcast::Sender<String>,
    rpc: &str,
    cfg: &Config,
    launch: &TokenLaunch,
    starting_weth_wei: u128,
    pool_supply_pct_at_gate: Option<u8>,
) -> Option<Verdict> {
    let ws_wired = !cfg.alchemy_ws.contains("REPLACE") && !cfg.alchemy_ws.is_empty();
    let pool = launch.pool_address.parse::<Address>();
    let pool = match (pool, ws_wired) {
        (Ok(pool), true) => pool,
        _ => {
            let v = safety::reject_verdict(
                &launch.token_address,
                "insufficient liquidity (no live swap feed configured to watch for it)",
            );
            persist_and_broadcast(store, events, &v).await;
            return None;
        }
    };

    tracing::info!(
        token = %launch.token_address,
        starting_weth_wei,
        min_liq_wei = cfg.min_liq_wei,
        "liquidity below floor at gate time; watching live swaps for it to arrive"
    );
    let crossed = watcher::watch_for_liquidity(
        cfg.alchemy_ws.clone(),
        pool,
        launch.weth_is_token0,
        starting_weth_wei,
        cfg.min_liq_wei,
        std::time::Duration::from_secs(cfg.liquidity_watch_ttl_secs),
    )
    .await;

    if !crossed {
        let v = safety::reject_verdict(
            &launch.token_address,
            "liquidity never crossed the floor within the watch window",
        );
        persist_and_broadcast(store, events, &v).await;
        return None;
    }

    tracing::info!(token = %launch.token_address, "liquidity crossed the floor; re-running full gate");
    // Same transient-RPC retry as the initial gate call in `run` — see its
    // comment for why `Err` here is a network blip, not a finding.
    let mut regate_result = run_gate(rpc, cfg, launch, pool_supply_pct_at_gate).await;
    for attempt in 1..=RPC_RETRY_ATTEMPTS {
        let Err(e) = &regate_result else { break };
        tracing::warn!(token = %launch.token_address, attempt, ?e, "re-gate errored (transient RPC failure); retrying");
        tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
        regate_result = run_gate(rpc, cfg, launch, pool_supply_pct_at_gate).await;
    }
    match regate_result {
        Ok(safety::GateOutcome::Pass(v)) => Some(v),
        Ok(safety::GateOutcome::Reject(v)) => {
            persist_and_broadcast(store, events, &v).await;
            None
        }
        Ok(safety::GateOutcome::Pending { .. }) => {
            // Our in-memory estimate crossed the floor but a fresh RPC read
            // still sees it below (estimate drift from a stream gap/
            // reconnect). Don't loop forever — fail closed as a reject.
            let v = safety::reject_verdict(
                &launch.token_address,
                "liquidity estimate drifted; re-check still below floor",
            );
            persist_and_broadcast(store, events, &v).await;
            None
        }
        Err(e) => {
            tracing::warn!(token = %launch.token_address, ?e, "re-gate still erroring after retries; treating as reject");
            let v = safety::reject_verdict(
                &launch.token_address,
                "gate error after retries on re-check",
            );
            persist_and_broadcast(store, events, &v).await;
            None
        }
    }
}

/// Full per-launch pipeline: gate -> persist+broadcast verdict -> (if passed)
/// timed scoring window.
///
/// `funding_tx` (M2): when present (Alchemy configured), each buy swap's tx is
/// handed to the background funding resolver, which traces the true originator
/// and its first funder and answers on a per-launch reply channel. Resolution
/// is entirely off this hot path — we only *request* here and fold *answers*
/// into the accumulator as they arrive. `None` (keyless dev run) leaves funding
/// unresolved, exactly as before M2.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    store: Store,
    events: broadcast::Sender<String>,
    cfg: Config,
    launch: TokenLaunch,
    funding_tx: Option<mpsc::Sender<FundingRequest>>,
    control: Arc<ControlState>,
    registry: ManagerRegistry,
    wallet: Option<(
        crate::execution::wallet::HotWallet,
        crate::execution::executor::NonceManager,
    )>,
) {
    // Deployer blocklist (docs/EDGE-ANALYSIS.md §7): a deployer with any prior
    // confirmed rug in our own trade history is hard-rejected here, before any
    // RPC/sim budget is spent on this launch — the cheapest possible reject,
    // ahead of even the bytecode/liquidity checks inside `run_gate`. Missing
    // (`None`, e.g. deployer resolution failed at detection time) just skips
    // the check rather than blocking anything — see `main::run_ingestion`'s
    // deployer capture. Self-growing: no separate list to maintain, see
    // `Store::is_deployer_blocklisted`.
    if let Some(deployer) = launch.deployer.as_deref() {
        match store.is_deployer_blocklisted(deployer).await {
            Ok(true) => {
                let v = safety::reject_verdict(
                    &launch.token_address,
                    "deployer blocklisted: prior confirmed rug from this address",
                );
                persist_and_broadcast(&store, &events, &v).await;
                return;
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(
                token = %launch.token_address, ?e,
                "deployer blocklist check failed; proceeding (infra issue, not a finding about this token)"
            ),
        }
    }

    let rpc = if cfg.alchemy_rpc.contains("REPLACE") || cfg.alchemy_rpc.is_empty() {
        cfg.public_rpc.clone()
    } else {
        cfg.alchemy_rpc.clone()
    };
    // First gate call: no pinned supply pct yet — this call's reading (within
    // ~1-2s of `PoolCreated`) is effectively the launch-time allocation and
    // becomes the pin for any later re-gate (see `run_gate`'s doc comment).
    //
    // `run_gate`'s only `Err` path is the bytecode/liquidity RPC reads at its
    // top (the honeypot sim's own errors are already retried and normalized to
    // `None` inside it — see above) — a transport failure there is exactly the
    // same class of transient network blip, so retry it the same way before
    // treating the launch as rejected.
    let mut gate_result = run_gate(&rpc, &cfg, &launch, None).await;
    for attempt in 1..=RPC_RETRY_ATTEMPTS {
        let Err(e) = &gate_result else { break };
        tracing::warn!(token = %launch.token_address, attempt, ?e, "gate errored (transient RPC failure); retrying");
        tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
        gate_result = run_gate(&rpc, &cfg, &launch, None).await;
    }
    let outcome = match gate_result {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(token = %launch.token_address, ?e, "gate still erroring after retries; treating as reject");
            safety::GateOutcome::Reject(safety::reject_verdict(
                &launch.token_address,
                "gate error after retries (transient RPC failure)",
            ))
        }
    };
    let verdict = match outcome {
        safety::GateOutcome::Pass(v) => v,
        safety::GateOutcome::Reject(v) => {
            persist_and_broadcast(&store, &events, &v).await;
            return;
        }
        safety::GateOutcome::Pending {
            pool_weth_wei,
            pool_supply_pct,
            ..
        } => {
            match handle_pending(
                &store,
                &events,
                &rpc,
                &cfg,
                &launch,
                pool_weth_wei,
                pool_supply_pct,
            )
            .await
            {
                Some(v) => v,
                None => return, // terminal verdict already persisted+broadcast inside handle_pending
            }
        }
    };
    persist_and_broadcast(&store, &events, &verdict).await;
    if !verdict.passed {
        return;
    }

    // Entry-MC gate input (docs/EDGE-ANALYSIS.md §13): total supply is a
    // static ERC-20 property, so — unlike `pool_token_supply_pct` — it's safe
    // to fetch exactly once here and reuse for every checkpoint below. Rate
    // this best-effort like the rest of the pipeline's optional signals:
    // `None` on RPC failure just means the entry-MC gate skips (never blocks)
    // for this launch, mirroring the frenzy/multiple guards' missing-data
    // convention. Persisted separately from the entry decision so a later
    // analysis pass doesn't need §13's after-the-fact backfill dance again.
    let total_supply = match launch.token_address.parse::<Address>() {
        Ok(token) => match chain::token_total_supply(&rpc, token).await {
            Ok(s) => {
                if let Err(e) = store.set_total_supply(&launch.token_address, s).await {
                    tracing::warn!(token = %launch.token_address, ?e, "failed to persist total_supply");
                }
                Some(s)
            }
            Err(e) => {
                tracing::warn!(token = %launch.token_address, ?e, "total_supply RPC read failed; entry-MC gate will skip for this launch");
                None
            }
        },
        Err(_) => None,
    };

    // Timed scoring window, fed by a LIVE per-pool Swap subscription (Phase 2).
    // We subscribe to the launched pool's swaps, drain decoded events into the
    // accumulator in real time, and snapshot+score at each checkpoint.
    let mut acc = MetricsAccumulator::new(now_secs());

    // Only wire the feed when a usable WS endpoint exists; otherwise fall back
    // to the old behavior (empty accumulator + honest marker) so a keyless dev
    // run still exercises persistence without pretending to observe activity.
    let ws_wired = !cfg.alchemy_ws.contains("REPLACE") && !cfg.alchemy_ws.is_empty();
    let mut swap_rx = if ws_wired {
        match launch.pool_address.parse::<alloy::primitives::Address>() {
            Ok(pool) => {
                let (tx, rx) = tokio::sync::mpsc::channel(1024);
                tokio::spawn(chain::swaps::stream_pool_swaps(
                    cfg.alchemy_ws.clone(),
                    pool,
                    launch.weth_is_token0,
                    tx,
                ));
                Some(rx)
            }
            Err(e) => {
                tracing::warn!(token = %launch.token_address, ?e, "bad pool address; scoring without live swaps");
                None
            }
        }
    } else {
        None
    };

    // Launch-price baseline (see `outcomes.rs` module docs / docs/TOFIX.md #4):
    // pinned from the FIRST usable swap observed on this post-gate subscription,
    // then never touched again. `Store::set_launch_price` is itself idempotent
    // (`WHERE launch_price_weth IS NULL`), but we still gate on this flag so a
    // passing token doesn't issue a redundant no-op UPDATE on every later swap.
    //
    // The flag only flips on a *successful* pin of a *positive* price: a
    // degenerate 0.0 decode (see `chain::weth_price_from_sqrt_price_x96`) must
    // not be pinned — it's non-NULL, so it would defeat the idempotent guard
    // and permanently strand this token on `evaluate_token`'s
    // `launch_price > 0.0` unknown-return fallback despite real trades. A
    // transient DB error likewise leaves the flag unset so the next swap
    // retries the pin.
    let mut launch_price_pinned = false;

    // M4 entry-staleness input: the launch-price baseline (first positive swap
    // price) and the most recent observed price. Their ratio is the "how far
    // has it run from launch" multiple `entry::decide_entry` guards on. Both
    // stay `None` until a positive-price swap is seen, in which case the entry
    // engine skips the multiple guard (see `EntryInputs::entry_multiple`).
    let mut launch_price_weth: Option<f64> = None;
    let mut last_price_weth: Option<f64> = None;

    // Funding resolution (M2): a per-launch reply channel the background resolver
    // answers on, plus a dedup set so each buy tx is only ever requested once.
    // Only wired when both a swap feed and the resolver exist.
    let (funding_reply_tx, mut funding_reply_rx) = if funding_tx.is_some() && swap_rx.is_some() {
        let (tx, rx) = mpsc::channel::<FundingResult>(256);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let mut requested_txs: HashSet<String> = HashSet::new();

    // Automated paper entry (M4 Task 4.1): open at most ONE paper scout per
    // launch, the first checkpoint the entry signal fires. `entered` makes it
    // fire once regardless of how many later checkpoints also qualify. In
    // `confirm` mode this instead means "proposed" (Task 4.4) — still at most
    // one proposal per launch.
    let mut entered = false;
    // Task 4.2: the checkpoint snapshot at the moment of entry, so a later
    // checkpoint's confirmation-add signal can compare against it (buyer
    // acceleration / falling concentration are deltas, not absolutes). `None`
    // until `entered` flips true. `confirm_added` makes the add fire at most
    // once, mirroring `entered`.
    let mut entry_buyers_per_min: Option<f64> = None;
    let mut entry_top10_pct: Option<f64> = None;
    let mut confirm_added = false;

    for wait in [30u64, 30, 60, 180] {
        // Drain live swaps (and funding replies) until this checkpoint's deadline.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(wait);
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break,
                // Live swap: pin the launch price once, request funding for buys,
                // and feed the accumulator.
                ev = async { swap_rx.as_mut().unwrap().recv().await }, if swap_rx.is_some() => {
                    match ev {
                        Some(ev) => {
                            if ev.price_weth_per_token > 0.0 {
                                last_price_weth = Some(ev.price_weth_per_token);
                                if launch_price_weth.is_none() {
                                    launch_price_weth = Some(ev.price_weth_per_token);
                                }
                            }
                            if !launch_price_pinned && ev.price_weth_per_token > 0.0 {
                                match store.set_launch_price(&launch.token_address, ev.price_weth_per_token).await {
                                    Ok(()) => launch_price_pinned = true,
                                    Err(e) => tracing::warn!(token = %launch.token_address, ?e, "failed to persist launch-price baseline; will retry on next swap"),
                                }
                            }
                            // Off-hot-path funding request: fire-and-forget per unique
                            // buy tx (never blocks — a full resolver queue just drops
                            // this one; there will be more buys).
                            if ev.is_buy {
                                if let (Some(ftx), Some(rtx), Some(hash)) =
                                    (funding_tx.as_ref(), funding_reply_tx.as_ref(), ev.tx_hash.as_ref())
                                {
                                    if requested_txs.insert(hash.clone()) {
                                        let _ = ftx.try_send(FundingRequest {
                                            tx_hash: hash.clone(),
                                            reply: rtx.clone(),
                                        });
                                    }
                                }
                            }
                            acc.record_swap(&ev, now_secs());
                        }
                        // Feed task gone; stop draining swaps but keep scoring (and
                        // still absorb any in-flight funding replies).
                        None => swap_rx = None,
                    }
                }
                // Resolved funding edge: fold it into the accumulator's diversity.
                res = async { funding_reply_rx.as_mut().unwrap().recv().await }, if funding_reply_rx.is_some() => {
                    match res {
                        Some(r) => acc.record_funding(&r.buyer, &r.funder),
                        None => funding_reply_rx = None,
                    }
                }
            }
        }

        let mut s = scoring::score_token(&acc.snapshot(now_secs(), verdict.pool_supply_pct));
        s.token_address = launch.token_address.clone();
        s.pool_address = launch.pool_address.clone();
        s.haircut_bps = verdict.haircut_bps;
        if !ws_wired {
            // No live feed available: the accumulator is empty and the score is
            // structurally 0. Mark it so an operator does not mistake a freshly
            // PASSed token for a genuine dud on the dashboard.
            s.explanation = format!(
                "[no live swap feed — on-chain activity unmeasured] {}",
                s.explanation
            );
        }
        if let Err(e) = store.insert_score(&s).await {
            tracing::warn!(token = %launch.token_address, ?e, "failed to persist score");
        }
        if let Ok(json) = serde_json::to_string(&s) {
            let _ = events.send(json);
        }

        // Automated entry (M4 Task 4.1, live-wired M5). The signal itself is
        // the pure `entry::decide_entry` (score threshold + staleness
        // tail-guards; no funding-diversity gate — see the plan's decision
        // 7). The stateful gates around it stay here: master enable, kill
        // switch, fire-once, and not-already-open. `confirm` mode (Task 4.4)
        // proposes instead of entering (the real send happens on approval,
        // in `server::approve_entry`); `auto` sends live directly via
        // `execution::live_enter` when a wallet is configured, and otherwise
        // skips (never silently falls back to paper — that would look like
        // it's working while spending no real money).
        if cfg.paper_auto_entry
            && !entered
            && control.entries_allowed()
            && matches!(
                control.mode(),
                ExecMode::Paper | ExecMode::Confirm | ExecMode::Auto
            )
        {
            let entry_multiple = match (last_price_weth, launch_price_weth) {
                (Some(last), Some(base)) if base > 0.0 => Some(last / base),
                _ => None,
            };
            let mc_weth = match (last_price_weth, total_supply) {
                (Some(price), Some(supply)) => Some(price * supply),
                _ => None,
            };
            let signal = crate::execution::entry::decide_entry(
                &crate::execution::entry::EntryInputs {
                    score: s.score,
                    age_secs: s.age_secs,
                    entry_multiple,
                    buyers_per_min: s.buyers_per_min,
                    mc_weth,
                },
                &crate::execution::entry::EntryParams::from_cfg(&cfg),
            );
            match signal {
                crate::execution::entry::EntryDecision::Enter => {
                    let (open, snapshot) =
                        exposure_snapshot_for(&store, &launch.token_address).await;
                    // One auto-scout per token (the manual hook can still stack).
                    if open.iter().any(|p| p.token_address == launch.token_address) {
                        tracing::debug!(token = %launch.token_address, "auto-entry skipped: already open");
                    } else {
                        let new_size_weth =
                            crate::execution::entry::wei_to_weth(cfg.scout_entry_wei);
                        match crate::execution::entry::check_exposure(
                            new_size_weth,
                            &snapshot,
                            &crate::execution::entry::ExposureLimits::from_control(&control, &cfg),
                        ) {
                            crate::execution::entry::EntryDecision::Enter => {
                                if matches!(control.mode(), ExecMode::Confirm) {
                                    match crate::execution::propose_entry(
                                        &launch.token_address,
                                        &store,
                                        &events,
                                        Some(s.score),
                                        Some(s.funding_sources),
                                        mc_weth,
                                        new_size_weth,
                                    )
                                    .await
                                    {
                                        Ok(pending_id) => {
                                            entered = true;
                                            entry_buyers_per_min = Some(s.buyers_per_min);
                                            entry_top10_pct = s.top10_pct;
                                            tracing::info!(pending_id, token = %launch.token_address, score = s.score, "entry proposed (confirm mode)");
                                        }
                                        Err(e) => {
                                            tracing::warn!(token = %launch.token_address, %e, "entry proposal failed")
                                        }
                                    }
                                } else if matches!(control.mode(), ExecMode::Auto) {
                                    match wallet.as_ref() {
                                        Some((hw, nonce)) => {
                                            match crate::execution::live_enter(
                                                &launch.token_address,
                                                &cfg,
                                                &store,
                                                &events,
                                                &control,
                                                &registry,
                                                hw,
                                                nonce,
                                                cfg.scout_entry_wei,
                                                Some(s.score),
                                                Some(s.funding_sources),
                                                mc_weth,
                                            )
                                            .await
                                            {
                                                Ok(id) => {
                                                    entered = true;
                                                    entry_buyers_per_min = Some(s.buyers_per_min);
                                                    entry_top10_pct = s.top10_pct;
                                                    tracing::info!(position = id, token = %launch.token_address, score = s.score, funding_sources = s.funding_sources, "LIVE auto-entry (M5)");
                                                }
                                                Err(e) => {
                                                    tracing::warn!(token = %launch.token_address, %e, "live auto-entry failed")
                                                }
                                            }
                                        }
                                        None => {
                                            tracing::error!(token = %launch.token_address, "auto mode active but no live wallet configured; skipping auto-entry rather than silently paper-trading");
                                        }
                                    }
                                } else {
                                    match crate::execution::paper_enter(
                                        &launch.token_address,
                                        &cfg,
                                        &store,
                                        &events,
                                        &control,
                                        &registry,
                                        cfg.scout_entry_wei,
                                        Some(s.score),
                                        Some(s.funding_sources),
                                        mc_weth,
                                    )
                                    .await
                                    {
                                        Ok(id) => {
                                            entered = true;
                                            entry_buyers_per_min = Some(s.buyers_per_min);
                                            entry_top10_pct = s.top10_pct;
                                            tracing::info!(position = id, token = %launch.token_address, score = s.score, funding_sources = s.funding_sources, "paper auto-entry (M4)");
                                        }
                                        Err(e) => {
                                            tracing::warn!(token = %launch.token_address, %e, "paper auto-entry failed")
                                        }
                                    }
                                }
                            }
                            crate::execution::entry::EntryDecision::Skip(reason) => {
                                tracing::debug!(token = %launch.token_address, reason, "auto-entry blocked by exposure limits");
                            }
                        }
                    }
                }
                crate::execution::entry::EntryDecision::Skip(reason) => {
                    tracing::debug!(token = %launch.token_address, score = s.score, reason, "auto-entry skipped");
                }
            }
        }

        // Confirmation add (M4 Task 4.2): once, inside the T+2-5min window,
        // while the scout stays open. Deliberately NOT gated on the current
        // `control.mode()` (Bugbot review, 2026-07-13): mode is a live,
        // global setting, not "how this specific launch was entered" — a
        // `confirm`-mode proposal approved via `server::approve_entry` opens
        // a real position with a real running manager exactly like the
        // `paper`/`auto` path, and mode may still read `confirm` at that
        // point. Whether there's actually something to add to is checked
        // below via `store.open_positions()` (the `still_open` check), which
        // is also `false` for a still-pending or rejected proposal — that
        // case is already a normal, silent skip, not a special case.
        if entered && !confirm_added && control.entries_allowed() {
            // `entry_buyers_per_min` is only `None` if we somehow got here
            // without having gone through the entry branch above (shouldn't
            // happen since that's the only place `entered` flips true) — skip
            // rather than fabricate a 0.0 baseline that could look like a
            // false "acceleration".
            if let Some(entry_bpm) = entry_buyers_per_min {
                let signal = crate::execution::entry::decide_confirm_add(
                    &crate::execution::entry::ConfirmInputs {
                        score: s.score,
                        age_secs: s.age_secs,
                        buyers_per_min_now: s.buyers_per_min,
                        buyers_per_min_at_entry: entry_bpm,
                        top10_pct_now: s.top10_pct,
                        top10_pct_at_entry: entry_top10_pct,
                    },
                    &crate::execution::entry::ConfirmParams::from_cfg(&cfg),
                );
                match signal {
                    crate::execution::entry::EntryDecision::Enter => {
                        let (open, snapshot) =
                            exposure_snapshot_for(&store, &launch.token_address).await;
                        let open_position_id = open
                            .iter()
                            .find(|p| p.token_address == launch.token_address && p.state == "open")
                            .map(|p| p.id);
                        if open_position_id.is_none() {
                            tracing::debug!(token = %launch.token_address, "confirmation add skipped: no open position (never entered, rejected, or already closed)");
                        } else {
                            let add_size_weth =
                                crate::execution::entry::wei_to_weth(cfg.confirm_add_wei);
                            match crate::execution::entry::check_exposure(
                                add_size_weth,
                                &snapshot,
                                &crate::execution::entry::ExposureLimits::from_control(
                                    &control, &cfg,
                                ),
                            ) {
                                crate::execution::entry::EntryDecision::Enter => {
                                    let (reply_tx, reply_rx) =
                                        tokio::sync::oneshot::channel::<bool>();
                                    if registry.try_send(
                                        open_position_id.expect("checked above"),
                                        ManagerCommand::ConfirmAdd {
                                            weth_in_wei: cfg.confirm_add_wei,
                                            reply: reply_tx,
                                        },
                                    ) {
                                        // Only mark this fire-once flag on a *confirmed*
                                        // success (Bugbot review, 2026-07-13) — a failed
                                        // attempt (transient sim/store error) should be
                                        // retried at the next checkpoint still inside the
                                        // window, not silently burned just because the
                                        // command was delivered. Bounded wait so a wedged
                                        // manager can't hang this checkpoint forever.
                                        match tokio::time::timeout(
                                            std::time::Duration::from_secs(15),
                                            reply_rx,
                                        )
                                        .await
                                        {
                                            Ok(Ok(true)) => {
                                                confirm_added = true;
                                                tracing::info!(token = %launch.token_address, score = s.score, "confirmation add signalled (M4 Task 4.2)");
                                            }
                                            Ok(Ok(false)) => {
                                                tracing::debug!(token = %launch.token_address, "confirmation add attempt failed; may retry next checkpoint");
                                            }
                                            Ok(Err(_)) => {
                                                tracing::debug!(token = %launch.token_address, "confirmation add reply channel dropped; may retry next checkpoint");
                                            }
                                            Err(_) => {
                                                tracing::warn!(token = %launch.token_address, "confirmation add timed out waiting for manager reply");
                                            }
                                        }
                                    } else {
                                        tracing::debug!(token = %launch.token_address, "confirmation add skipped: manager not reachable");
                                    }
                                }
                                crate::execution::entry::EntryDecision::Skip(reason) => {
                                    tracing::debug!(token = %launch.token_address, reason, "confirmation add blocked by exposure limits");
                                }
                            }
                        }
                    }
                    crate::execution::entry::EntryDecision::Skip(reason) => {
                        tracing::debug!(token = %launch.token_address, score = s.score, reason, "confirmation add skipped");
                    }
                }
            }
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
