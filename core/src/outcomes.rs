//! Outcome tracking: re-check each launched token after it ages and label it
//! `rugged` / `died` / `survived` / `ran`, populating the `outcomes` table — the
//! labelled dataset that Phase 2 tunes its scoring/entry model against.
//!
//! Phase 1 does NOT trade. This module only OBSERVES on-chain state (pool WETH
//! liquidity + a revm re-sim for sellability) and records a label.
//!
//! ## Launch-price baseline (docs/TOFIX.md #4 / docs/STATUS.md Next steps #1)
//!
//! `return_mult = price_now / price_launch - 1` needs a launch-time price.
//! `PoolCreated` itself is useless for this (pools launch with 0 WETH here —
//! there's no meaningful price until the first real trade), so
//! `pipeline::run` pins `launches.launch_price_weth` from the token's first
//! observed *post-gate* swap and never overwrites it (see
//! `Store::set_launch_price`). `evaluate_token` then reads a *current* price
//! via a fresh `slot0()` RPC call ([`chain::pool_price_weth_per_token`]) and
//! computes a real `return_mult` whenever a baseline exists.
//!
//! It doesn't always exist: pre-migration rows, and any token that passed the
//! gate but was never actually traded, have `launch_price_weth = NULL`. For
//! those we fall back to the historical `return_mult = 0.0` (neutral — "ran"
//! cannot be emitted) and store `return_5m/1h/24h` as NULL (genuinely
//! *unknown*), never a fabricated `0.0`, so the tuning dataset isn't poisoned.
//!
//! Known caveat for tokens that passed via the `Pending`-then-liquidity-crossed
//! path (see `pipeline::handle_pending`): the scoring swap subscription only
//! starts once the verdict flips to `passed`, so its "first observed swap" is
//! the first swap *after* re-gating, not the token's literal first-ever trade
//! — which may already reflect whatever burst of activity crossed the
//! liquidity floor. Documented, not hidden; a more precise baseline would need
//! the pending-watcher's own swap stream wired into this too, deferred for now.
//!
//! ## Other Phase-1 simplifications (deliberate, documented — not hidden)
//!
//! * **No USD oracle → liquidity threshold is WETH-denominated.** The plan's
//!   [`label_outcome`] takes `liquidity_usd` with a `$1000` cutoff. Phase 1 has
//!   no price feed to convert WETH→USD (fabricating one is forbidden), so the
//!   real "is the pool dead?" check runs in WETH terms against a floor derived
//!   from the entry gate's `min_liq_wei`, and we encode only its boolean result
//!   into `label_outcome`'s `liquidity_usd` contract (below floor → `0.0` so it
//!   labels `died`; at/above floor → a large sentinel so the USD cutoff never
//!   fires). [`label_outcome`] stays the single source of labelling logic.
//! * **Continuous re-check between 5m and 24h (vs three discrete snapshots).**
//!   The scheduler re-evaluates every non-terminal token on each tick from the
//!   5-minute horizon until it either turns terminal (`rugged`/`died`) or ages
//!   past the re-check window and settles as `survived`. Each of `return_5m` /
//!   `return_1h` / `return_24h` freezes (via `Store::upsert_outcome`'s
//!   `COALESCE`) the *first* `return_mult` computed once the token's age has
//!   crossed that horizon — an approximation of a discrete checkpoint, not an
//!   exact one (it can lag by up to one tick/throttle interval past the exact
//!   horizon). See `Store::launches_due_for_outcome` for why the survived
//!   window is 25h, not 24h (otherwise `return_24h` could never be reached).
//! * **Sim/RPC errors are NOT treated as rugs.** If the re-sim or an RPC read
//!   errors (e.g. no credentials, transient failure), the token is skipped this
//!   tick and retried next tick, rather than mislabelled `rugged` — a false rug
//!   would poison the Phase-2 dataset.
//!
//! LIVE NOTE: this scheduler's on-chain path cannot be smoke-tested in an
//! environment without RPC/Alchemy access. The pure labelling function
//! [`label_outcome`] is unit-tested; the RPC/sim/DB wiring is compiled and
//! structured but its live behaviour is exercised only against a real chain.

use crate::{
    chain,
    config::Config,
    safety::simulate::{simulate_round_trip, SimParams},
    store::Store,
};
use alloy::primitives::Address;
use futures_util::stream::StreamExt;
use std::time::Duration;

/// return_mult is (price_now / price_launch - 1); liquidity_usd is current.
pub fn label_outcome(unsellable: bool, return_mult: f64, liquidity_usd: f64) -> &'static str {
    if unsellable {
        return "rugged";
    }
    if liquidity_usd < 1000.0 {
        return "died";
    }
    if return_mult >= 5.0 {
        return "ran";
    }
    "survived"
}

/// A row destined for the `outcomes` table. `return_*` mirror the NUMERIC
/// columns and are `None` when the value is *unknown* (Phase 1 — see module
/// docs); `label` mirrors the nullable `label TEXT` column.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub token_address: String,
    pub label: Option<String>,
    pub return_5m: Option<f64>,
    pub return_1h: Option<f64>,
    pub return_24h: Option<f64>,
}

/// A launch the tracker still needs to (re-)label, plus its current age. The
/// store selects these; the scheduler evaluates each one.
#[derive(Debug, Clone)]
pub struct OutcomeCandidate {
    pub token_address: String,
    pub pool_address: String,
    pub weth_is_token0: bool,
    /// Seconds since `detected_at`. Used to route which `return_*` bucket(s)
    /// are due to be frozen this tick (see module docs).
    pub age_secs: f64,
    /// The pinned launch-time baseline (see module docs), or `None` if never
    /// captured. `Some` is what makes a real `return_mult` computable.
    pub launch_price_weth: Option<f64>,
}

/// Pick the RPC endpoint the same way the pipeline does: prefer Alchemy, fall
/// back to the public RPC when the Alchemy URL is unset (`REPLACE`) or empty.
fn pick_rpc(cfg: &Config) -> String {
    if cfg.alchemy_rpc.contains("REPLACE") || cfg.alchemy_rpc.is_empty() {
        cfg.public_rpc.clone()
    } else {
        cfg.alchemy_rpc.clone()
    }
}

/// Evaluate a single candidate against *current* chain state and produce its
/// [`Outcome`]. Returns `Err` (so the caller skips + retries) if any RPC read or
/// the re-sim errors — a transient failure must NOT be recorded as a rug.
pub async fn evaluate_token(
    rpc: &str,
    cfg: &Config,
    c: &OutcomeCandidate,
) -> anyhow::Result<Outcome> {
    let pool: Address = c.pool_address.parse()?;
    let token: Address = c.token_address.parse()?;
    let weth: Address = crate::detector::WETH.parse()?;

    // Liquidity NOW: WETH held by the pool (wei).
    let pool_weth_wei = chain::pool_weth_balance(rpc, weth, pool).await?;

    // Sellability NOW: the same revm buy→transfer→sell round-trip used by the
    // entry gate. Unsellable if the sell leg fails or the round-trip is flagged
    // as a honeypot (haircut == u64::MAX). Errors propagate → caller skips.
    let sim = simulate_round_trip(SimParams {
        rpc_url: rpc.to_string(),
        pool,
        token,
        weth,
        weth_is_token0: c.weth_is_token0,
        weth_in_wei: cfg.scout_size_wei,
    })
    .await?;
    let unsellable = !sim.sell_ok || sim.haircut_bps == u64::MAX;

    // WETH-denominated liquidity floor (see module docs): a pool that has fallen
    // below a quarter of the launch-time minimum is treated as dead. We only
    // pass the boolean result into label_outcome's `liquidity_usd` contract.
    let floor_wei = cfg.min_liq_wei / 4;
    let liquidity_proxy = if pool_weth_wei < floor_wei { 0.0 } else { 1e12 };

    // Real return_mult only when a launch-price baseline was actually pinned
    // (see module docs) — otherwise it's genuinely unknown, not 0.0.
    let return_mult = match c.launch_price_weth {
        Some(launch_price) if launch_price > 0.0 => {
            let current_price =
                chain::pool_price_weth_per_token(rpc, pool, c.weth_is_token0).await?;
            Some(current_price / launch_price - 1.0)
        }
        _ => None,
    };

    let label = label_outcome(unsellable, return_mult.unwrap_or(0.0), liquidity_proxy);

    // Freeze each horizon bucket the first time this token's age crosses it
    // (Store::upsert_outcome's COALESCE keeps whatever was already frozen).
    // return_5m has no lower age gate: `launches_due_for_outcome` already only
    // selects candidates past the 5-minute horizon, so the first evaluation
    // ever *is* the 5m snapshot.
    let return_5m = return_mult;
    let return_1h = return_mult.filter(|_| c.age_secs >= 3600.0);
    let return_24h = return_mult.filter(|_| c.age_secs >= 86_400.0);

    Ok(Outcome {
        token_address: c.token_address.clone(),
        label: Some(label.to_string()),
        return_5m,
        return_1h,
        return_24h,
    })
}

/// Max tokens evaluated concurrently within a single tick. IO-bound overlap of
/// the per-token RPC round-trips; kept modest so a burst of 5 concurrent reads
/// doesn't trip the RPC provider's per-second rate limit (which would just
/// re-manufacture the timeouts this batching is meant to remove). Tune upward
/// only with a measured RPC budget.
const OUTCOME_CONCURRENCY: usize = 5;

/// Background scheduler: every 60s, pull a bounded batch of launches that have
/// aged past the 5-minute horizon and aren't yet terminally labelled, evaluate
/// them (up to [`OUTCOME_CONCURRENCY`] at once, each under a hard per-token
/// timeout), and upsert the label into `outcomes`. Runs forever.
///
/// Draining, not just observing: the batch is capped newest-first with a small
/// oldest reserve (see [`Store::launches_due_for_outcome`]) and each token has a
/// hard timeout, so one hung RPC read can no longer stall the whole tick — the
/// mechanism that previously let the backlog grow without bound. `backlog_size`
/// is logged each tick so that growth is visible in metrics.
pub async fn run_tracker(store: Store, cfg: Config, heartbeat: crate::supervise::Heartbeat) {
    let rpc = pick_rpc(&cfg);
    let timeout = Duration::from_secs(cfg.outcome_eval_timeout_secs);
    // Split the batch cap into a freshest-first bulk + a small oldest reserve so
    // the existing backlog still drains instead of being perpetually starved by
    // fresh inflow. e.g. cap 20 -> 15 newest + 5 oldest.
    let oldest_limit = (cfg.outcome_batch_max / 4).clamp(1, 5);
    let newest_limit = (cfg.outcome_batch_max - oldest_limit).max(1);
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tracing::info!(
        batch_max = cfg.outcome_batch_max,
        concurrency = OUTCOME_CONCURRENCY,
        eval_timeout_secs = cfg.outcome_eval_timeout_secs,
        "outcome tracker started (5m/1h/24h horizons)"
    );
    loop {
        tick.tick().await;
        // Beat before doing the tick's work: proves the scheduler loop is
        // turning to the supervisor's `/health` probe even on a tick that finds
        // nothing due. The staleness threshold is set well above this 60s
        // cadence in `main.rs`.
        heartbeat.beat();
        let (due, backlog_size) = match store
            .launches_due_for_outcome(newest_limit, oldest_limit, cfg.outcome_max_eval_failures)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(?e, "outcome tracker: due-query failed; retrying next tick");
                continue;
            }
        };
        tracing::info!(backlog_size, batch = due.len(), "outcome tracker tick");

        futures_util::stream::iter(due)
            .for_each_concurrent(OUTCOME_CONCURRENCY, |c| {
                let store = &store;
                let rpc = &rpc;
                let cfg = &cfg;
                async move {
                    tracing::debug!(token = %c.token_address, age_secs = c.age_secs, "re-checking outcome");
                    // On success we upsert (which also resets the token's
                    // failure counter). A failure (transient error or timeout)
                    // yields a reason we record below.
                    let fail_reason = match tokio::time::timeout(timeout, evaluate_token(rpc, cfg, &c)).await {
                        Ok(Ok(o)) => {
                            if let Err(e) = store.upsert_outcome(&o).await {
                                tracing::warn!(token = %c.token_address, ?e, "failed to upsert outcome");
                            }
                            None
                        }
                        Ok(Err(e)) => {
                            tracing::warn!(token = %c.token_address, ?e, "outcome eval failed");
                            Some("eval_error")
                        }
                        Err(_elapsed) => {
                            tracing::warn!(token = %c.token_address, timeout_secs = cfg.outcome_eval_timeout_secs, "outcome eval timed out");
                            Some("timeout")
                        }
                    };
                    // Poison-pill accounting: a strike throttles the token off
                    // the every-tick fast path immediately, and after
                    // cfg.outcome_max_eval_failures consecutive strikes the due
                    // query gives up on it, so a hang-on-eval contract can't
                    // monopolize the batch. See Store::record_outcome_failure.
                    if let Some(reason) = fail_reason {
                        match store.record_outcome_failure(&c.token_address).await {
                            Ok(fails) if fails >= cfg.outcome_max_eval_failures => tracing::warn!(
                                token = %c.token_address, fails, reason,
                                "outcome eval failed repeatedly; giving up (poison pill)"
                            ),
                            Ok(fails) => tracing::debug!(
                                token = %c.token_address, fails, reason,
                                "outcome eval failure recorded; throttled, will retry later"
                            ),
                            Err(e) => tracing::warn!(
                                token = %c.token_address, ?e,
                                "failed to record outcome eval failure"
                            ),
                        }
                    }
                }
            })
            .await;
    }
}
