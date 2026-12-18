//! Automatic float rebalancing across Hot/V2/V3/V4 custody buckets
//! (2026-07-30 — closes the gap where `v2_insufficient_float` /
//! `v4_insufficient_float` skips (`copytrade::watcher::classify_v2_entry_error`
//! / `classify_v4_entry_error`) just silently drop the trade until an operator
//! notices and calls `POST /wallet/transfer` by hand).
//!
//! Policy, not new plumbing: [`treasury::plan`]/[`treasury::execute`] already
//! do all the on-chain work and the allowlisted-pair/gas-floor validation.
//! This module only decides *when* and *how much* to move:
//!
//! * Each of V2/V3/V4 has an operator-set `min`/`target` float level
//!   (`FLOAT_MIN_*`/`FLOAT_TARGET_*`). A venue at/above its `min` is left
//!   alone — `0.0` (the config default) means "never manage this venue".
//! * A venue below `min` is topped back up to `target` (never past it — see
//!   [`decide`]), sourced from another venue's surplus over *its own*
//!   `target` where a direct allowlisted [`treasury`] pair exists (today only
//!   V3<->V4), otherwise from Hot.
//! * [`RebalanceState`] tracks a per-`(from, to)` cooldown so the periodic
//!   tick and the reactive post-skip trigger (fired from the same call sites
//!   that already classify an insufficient-float error) can't stack into a
//!   rapid-fire loop.
//!
//! Wired in two places: a `supervise::spawn_supervised` periodic tick
//! (`run`, spawned from `main.rs` whenever a live wallet is configured), and
//! [`trigger`] called fire-and-forget right after a live entry is refused for
//! insufficient float. Both are cheap, harmless no-ops while the
//! dashboard-toggleable `control::ControlState::float_rebalance_enabled`
//! master switch is off (the default) — see [`tick_once`].

use crate::config::Config;
use crate::control::ControlState;
use crate::execution::executor::NonceManager;
use crate::execution::treasury::{self, Balances, FloatBucket, TransferResult};
use crate::execution::wallet::HotWallet;
use crate::supervise::Heartbeat;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Per-venue min/target float levels, config-derived. Hot has no target — it
/// is the reserve everything else draws from.
#[derive(Debug, Clone, Copy)]
pub struct Targets {
    pub v2_min: f64,
    pub v2_target: f64,
    pub v3_min: f64,
    pub v3_target: f64,
    pub v4_min: f64,
    pub v4_target: f64,
}

impl Targets {
    pub fn from_cfg(cfg: &Config) -> Self {
        Self {
            v2_min: cfg.float_min_v2_eth,
            v2_target: cfg.float_target_v2_eth,
            v3_min: cfg.float_min_v3_eth,
            v3_target: cfg.float_target_v3_eth,
            v4_min: cfg.float_min_v4_eth,
            v4_target: cfg.float_target_v4_eth,
        }
    }

    fn min(&self, b: FloatBucket) -> f64 {
        match b {
            FloatBucket::V2 => self.v2_min,
            FloatBucket::V3 => self.v3_min,
            FloatBucket::V4 => self.v4_min,
            FloatBucket::Hot => 0.0,
        }
    }

    fn target(&self, b: FloatBucket) -> f64 {
        match b {
            FloatBucket::V2 => self.v2_target,
            FloatBucket::V3 => self.v3_target,
            FloatBucket::V4 => self.v4_target,
            FloatBucket::Hot => 0.0,
        }
    }
}

fn balance_of(b: FloatBucket, bal: &Balances) -> f64 {
    match b {
        FloatBucket::Hot => bal.hot_eth,
        FloatBucket::V2 => bal.v2_weth,
        FloatBucket::V3 => bal.v3_weth,
        FloatBucket::V4 => bal.v4_eth,
    }
}

/// The one venue (other than Hot) with a direct allowlisted `treasury` route
/// to `to` — see `treasury::preview`. V2 only connects to Hot today, so a low
/// V2 float always sources from Hot.
fn direct_surplus_source(to: FloatBucket) -> Option<FloatBucket> {
    match to {
        FloatBucket::V3 => Some(FloatBucket::V4),
        FloatBucket::V4 => Some(FloatBucket::V3),
        _ => None,
    }
}

/// Pure decision: is any venue below its configured `min`, and if so where
/// should the top-up come from? `None` means every managed venue is
/// healthy — the common case on every tick. Checked in a fixed V2, V3, V4
/// order; ties (two venues low at once) are resolved one per call; the next
/// tick catches the other.
pub fn decide(targets: &Targets, bal: &Balances) -> Option<(FloatBucket, FloatBucket, f64)> {
    for to in [FloatBucket::V2, FloatBucket::V3, FloatBucket::V4] {
        let min = targets.min(to);
        if min <= 0.0 {
            continue; // unmanaged venue
        }
        let have = balance_of(to, bal);
        if have >= min {
            continue;
        }
        let target = targets.target(to).max(min);
        let need = target - have;
        if need <= 0.0 {
            continue;
        }
        // Prefer a venue that is itself above its own target (real surplus)
        // via a direct pair, so a move never pushes the source below what
        // it's supposed to keep on hand. Capped at that surplus even if it
        // doesn't fully cover `need` — the remainder waits for a later tick
        // rather than reaching past a healthy venue's own target.
        if let Some(from) = direct_surplus_source(to) {
            let from_surplus = (balance_of(from, bal) - targets.target(from)).max(0.0);
            if from_surplus > 0.0 {
                return Some((from, to, need.min(from_surplus)));
            }
        }
        return Some((FloatBucket::Hot, to, need));
    }
    None
}

/// Per-`(from, to)` cooldown tracker, shared (cheap clone, `Arc`-backed)
/// between the periodic tick and the reactive post-skip trigger so neither
/// can re-fire the same move within `float_rebalance_cooldown_secs`.
#[derive(Clone, Default)]
pub struct RebalanceState {
    last_move: Arc<Mutex<HashMap<(FloatBucket, FloatBucket), Instant>>>,
}

/// Process-wide singleton so the periodic tick (`main.rs`, holding its own
/// clone from boot) and the reactive trigger (called deep inside
/// `copytrade::watcher`'s per-trade call sites, which have no clean path to
/// thread a `RebalanceState` through every intermediate function signature)
/// always share the same cooldown map — two clones of a fresh
/// `RebalanceState` would defeat the cooldown entirely.
static GLOBAL: OnceLock<RebalanceState> = OnceLock::new();

impl RebalanceState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The process-wide shared instance. Cheap to call repeatedly (`Arc`
    /// clone after the first call).
    pub fn global() -> Self {
        GLOBAL.get_or_init(Self::new).clone()
    }

    fn ready(&self, from: FloatBucket, to: FloatBucket, cooldown: Duration) -> bool {
        let map = self.last_move.lock().expect("rebalance cooldown mutex poisoned");
        match map.get(&(from, to)) {
            Some(t) => t.elapsed() >= cooldown,
            None => true,
        }
    }

    fn mark(&self, from: FloatBucket, to: FloatBucket) {
        let mut map = self.last_move.lock().expect("rebalance cooldown mutex poisoned");
        map.insert((from, to), Instant::now());
    }
}

type Wallet = (HotWallet, NonceManager);

/// Run one rebalance check: read live balances, decide, and (subject to the
/// cooldown) execute. `Ok(None)` covers every "nothing to do" case (killed,
/// no venue below its min, or the decided move is still cooling down) —
/// callers that only care about errors worth logging can match on that.
pub async fn tick_once(
    cfg: &Config,
    wallet: &Wallet,
    control: &ControlState,
    state: &RebalanceState,
) -> Result<Option<TransferResult>, String> {
    // Dashboard-toggleable (`control::ControlState::float_rebalance_enabled`,
    // `/control/float-rebalance`) — checked first so a disabled autorebalancer
    // never makes an RPC call, matching `copy_allow_v2`/`copy_allow_v4`'s
    // "off is a true no-op" posture.
    if !control.float_rebalance_enabled() || control.is_killed() {
        return Ok(None);
    }
    let (hw, nonce) = wallet;
    let targets = Targets::from_cfg(cfg);
    let balances = treasury::read_balances(cfg, hw).await?;
    let Some((from, to, amount)) = decide(&targets, &balances) else {
        return Ok(None);
    };
    let cooldown = Duration::from_secs(cfg.float_rebalance_cooldown_secs);
    if !state.ready(from, to, cooldown) {
        return Ok(None);
    }

    let plan = treasury::plan(from, to, amount, &balances)
        .map_err(|e| format!("autorebalance plan {from:?}->{to:?} {amount}: {}", e.as_str()))?;
    // Marked before execute, not after: a slow/failed execute must not leave
    // the door open for a second concurrent attempt on the same pair.
    state.mark(from, to);
    let result = treasury::execute(cfg, hw, nonce, control, &plan, &balances)
        .await
        .map_err(|e| format!("autorebalance execute {from:?}->{to:?}: {}", e.message()))?;
    tracing::info!(
        from = plan.from.as_str(),
        to = plan.to.as_str(),
        amount_eth = plan.amount_eth,
        txs = ?result.txs,
        "autorebalance: float moved"
    );
    Ok(Some(result))
}

/// Periodic driver, spawned via `supervise::spawn_supervised` from `main.rs`
/// whenever a live wallet is configured (independent of the dashboard
/// `float_rebalance_enabled` switch — `tick_once` no-ops cheaply while it's
/// off, so there's nothing to gain by not running the loop). Beats every
/// tick regardless of outcome (a healthy "nothing to do" tick is still
/// forward progress).
pub async fn run(
    cfg: Config,
    wallet: Wallet,
    control: Arc<ControlState>,
    state: RebalanceState,
    heartbeat: Heartbeat,
) {
    let period = Duration::from_secs(cfg.float_rebalance_interval_secs.max(5));
    let mut tick = tokio::time::interval(period);
    loop {
        tick.tick().await;
        heartbeat.beat();
        if let Err(e) = tick_once(&cfg, &wallet, &control, &state).await {
            tracing::warn!(error = %e, "autorebalance tick failed");
        }
    }
}

/// Fire-and-forget immediate check, called right after a live entry is
/// refused for insufficient float (`v2_insufficient_float` /
/// `v4_insufficient_float`) so the *next* leader buy on that venue has a
/// chance of finding the float already topped up, instead of waiting up to a
/// full `float_rebalance_interval_secs` for the periodic tick. A no-op when
/// autorebalancing is disabled (`control.float_rebalance_enabled()`), killed,
/// or the cooldown is still active — `tick_once` makes all of those checks,
/// so this just gets it off the caller's hot path.
pub fn trigger(cfg: Config, wallet: Wallet, control: Arc<ControlState>, state: RebalanceState) {
    tokio::spawn(async move {
        if let Err(e) = tick_once(&cfg, &wallet, &control, &state).await {
            tracing::warn!(error = %e, "autorebalance reactive trigger failed");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assert a `decide` result matches, tolerating float rounding in the
    /// amount (same epsilon style as `treasury`'s own tests).
    fn assert_decision(
        got: Option<(FloatBucket, FloatBucket, f64)>,
        want: (FloatBucket, FloatBucket, f64),
    ) {
        match got {
            Some((from, to, amount)) => {
                assert_eq!(from, want.0);
                assert_eq!(to, want.1);
                assert!(
                    (amount - want.2).abs() < 1e-9,
                    "amount {amount} != {}",
                    want.2
                );
            }
            None => panic!("expected Some({want:?}), got None"),
        }
    }

    fn targets(v2: (f64, f64), v3: (f64, f64), v4: (f64, f64)) -> Targets {
        Targets {
            v2_min: v2.0,
            v2_target: v2.1,
            v3_min: v3.0,
            v3_target: v3.1,
            v4_min: v4.0,
            v4_target: v4.1,
        }
    }

    #[test]
    fn healthy_balances_need_no_move() {
        let t = targets((0.05, 0.1), (0.05, 0.1), (0.05, 0.1));
        let bal = Balances {
            hot_eth: 1.0,
            v2_weth: 0.1,
            v3_weth: 0.1,
            v4_eth: 0.1,
        };
        assert_eq!(decide(&t, &bal), None);
    }

    #[test]
    fn zero_min_means_unmanaged() {
        let t = targets((0.0, 0.0), (0.05, 0.1), (0.05, 0.1));
        let bal = Balances {
            hot_eth: 1.0,
            v2_weth: 0.0,
            v3_weth: 0.1,
            v4_eth: 0.1,
        };
        assert_eq!(decide(&t, &bal), None);
    }

    #[test]
    fn low_v2_sources_from_hot_only_v2_has_no_direct_peer() {
        let t = targets((0.05, 0.1), (0.05, 0.1), (0.05, 0.1));
        let bal = Balances {
            hot_eth: 1.0,
            v2_weth: 0.01,
            v3_weth: 0.2,
            v4_eth: 0.2,
        };
        assert_decision(decide(&t, &bal), (FloatBucket::Hot, FloatBucket::V2, 0.09));
    }

    #[test]
    fn low_v4_prefers_v3_surplus_over_hot() {
        let t = targets((0.05, 0.1), (0.05, 0.1), (0.05, 0.1));
        let bal = Balances {
            hot_eth: 1.0,
            v2_weth: 0.1,
            v3_weth: 0.3, // 0.2 above its own target
            v4_eth: 0.01,
        };
        assert_decision(decide(&t, &bal), (FloatBucket::V3, FloatBucket::V4, 0.09));
    }

    #[test]
    fn low_v4_falls_back_to_hot_when_v3_has_no_surplus() {
        let t = targets((0.05, 0.1), (0.05, 0.1), (0.05, 0.1));
        let bal = Balances {
            hot_eth: 1.0,
            v2_weth: 0.1,
            v3_weth: 0.1, // exactly at its own target — no surplus to give
            v4_eth: 0.01,
        };
        assert_decision(decide(&t, &bal), (FloatBucket::Hot, FloatBucket::V4, 0.09));
    }

    #[test]
    fn move_from_surplus_venue_is_capped_at_that_surplus() {
        let t = targets((0.05, 0.1), (0.05, 0.1), (0.05, 0.1));
        let bal = Balances {
            hot_eth: 1.0,
            v3_weth: 0.12, // only 0.02 above its own target
            v2_weth: 0.1,
            v4_eth: 0.0, // needs 0.1 to reach target
        };
        assert_decision(decide(&t, &bal), (FloatBucket::V3, FloatBucket::V4, 0.02));
    }

    #[test]
    fn cooldown_blocks_a_repeat_move_on_the_same_pair() {
        let state = RebalanceState::new();
        assert!(state.ready(FloatBucket::Hot, FloatBucket::V2, Duration::from_secs(300)));
        state.mark(FloatBucket::Hot, FloatBucket::V2);
        assert!(!state.ready(FloatBucket::Hot, FloatBucket::V2, Duration::from_secs(300)));
        // A different pair is unaffected.
        assert!(state.ready(FloatBucket::Hot, FloatBucket::V4, Duration::from_secs(300)));
    }
}
