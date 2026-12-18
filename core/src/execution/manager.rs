//! Position manager + exit engine (Milestone 1, Tasks 1.2 + 1.3).
//!
//! One watch task per open position (mirroring `watcher::watch_for_liquidity`):
//! it tracks price from the pool's live swap stream (falling back to a `slot0`
//! poll when the stream is quiet), maintains the trailing-stop high-water mark,
//! runs periodic rug checks, and evaluates the exit rules. Every state
//! transition is persisted **synchronously** before it's considered done, and
//! every send is gated on the kill switch.
//!
//! The decision itself — [`decide_exit`] — is a **pure function** of price +
//! position state + config, so the whole exit policy is deterministically
//! unit-tested with no RPC. The task around it just feeds it real numbers and
//! executes what it returns.

use super::executor::{
    execute_buy, execute_sell, execute_v2_buy, execute_v2_sell, execute_v4_buy, execute_v4_sell,
    NonceManager,
};
use super::paper::{
    buy_fill_is_actionable, simulate_paper_buy, simulate_paper_buy_v4, simulate_paper_sell,
    simulate_paper_sell_v4, Fill,
};
use super::route::PositionRoute;
use super::wallet::HotWallet;
use super::{
    broadcast_event, now_secs, pick_rpc, ForceCloseOutcome, ManagerCommand, ManagerRegistry,
    PositionEvent,
};
use crate::chain;
use crate::config::Config;
use crate::control::ControlState;
use crate::safety::simulate::{simulate_round_trip, SimParams};
use crate::store::Store;
use crate::types::{NewOrder, Position, PositionUpdate};
use crate::venues::pool_key::{self, parse_pool_manager, PoolKey};
use crate::venues::route_plan::RoutePlanRecord;
use alloy::primitives::{Address, B256};
use anyhow::{anyhow, bail, ensure};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};

/// Venue-specific context for one managed position. Resolved once at manager
/// startup via [`resolve_manager_venue`] — never by parsing a synthetic
/// `v4:<pool_id>` launch address.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // V4 carries RoutePlanRecord; V3 is tiny
enum ManagerVenue {
    V2 {
        pool: Address,
        token: Address,
        weth: Address,
        weth_is_token0: bool,
        fee_bps: u64,
    },
    V3 {
        pool: Address,
        token: Address,
        weth: Address,
        weth_is_token0: bool,
    },
    V4 {
        pool_manager: Address,
        token: Address,
        pool_id: B256,
        key: PoolKey,
        weth_is_currency0: bool,
        /// `Some` for live V4 (and any row that carries a verified plan).
        /// Legacy paper V4 rows use `None` and paper fill adapters only.
        record: Option<RoutePlanRecord>,
    },
}

/// Resolve the venue context before registry registration. Live V4 requires a
/// verified [`PositionRoute`]; legacy paper V4 resolves via `pool_id` +
/// `v4_pools` without a route plan.
async fn resolve_manager_venue(
    cfg: &Config,
    store: &Store,
    pos: &Position,
) -> anyhow::Result<ManagerVenue> {
    if pos.route_venue == "v4" && pos.route_plan_json.is_none() {
        ensure!(
            pos.mode != "live",
            "live V4 position missing route_plan_json"
        );
        return resolve_v4_paper_venue(cfg, store, pos).await;
    }
    let route = PositionRoute::from_position(cfg, store, pos).await?;
    match route {
        PositionRoute::V2 {
            pool,
            token,
            weth,
            weth_is_token0,
            fee_bps,
        } => Ok(ManagerVenue::V2 {
            pool,
            token,
            weth,
            weth_is_token0,
            fee_bps,
        }),
        PositionRoute::V3 {
            pool,
            token,
            weth,
            weth_is_token0,
        } => Ok(ManagerVenue::V3 {
            pool,
            token,
            weth,
            weth_is_token0,
        }),
        PositionRoute::V4 {
            pool_manager,
            token,
            record,
        } => {
            let hop = record
                .plan
                .hops()
                .first()
                .ok_or_else(|| anyhow!("V4 route plan has no hops"))?;
            let pool_id = hop
                .pool_id
                .ok_or_else(|| anyhow!("V4 route hop missing pool_id"))?;
            let key = hop
                .implied_pool_key()
                .ok_or_else(|| anyhow!("V4 route hop missing implied PoolKey"))?;
            let weth_is_currency0 = key
                .weth_is_currency0()
                .ok_or_else(|| anyhow!("V4 pool is not native/WETH-quoted on either side"))?;
            ensure!(
                key.contains(token),
                "V4 route pool does not trade position token"
            );
            Ok(ManagerVenue::V4 {
                pool_manager,
                token,
                pool_id,
                key,
                weth_is_currency0,
                record: Some(record),
            })
        }
    }
}

async fn resolve_v4_paper_venue(
    cfg: &Config,
    store: &Store,
    pos: &Position,
) -> anyhow::Result<ManagerVenue> {
    let pool_id_str = pos
        .pool_id
        .as_deref()
        .ok_or_else(|| anyhow!("paper V4 position missing pool_id"))?;
    let pool_id: B256 = pool_id_str
        .parse()
        .map_err(|_| anyhow!("unparseable paper V4 pool_id {pool_id_str}"))?;
    let pool_manager = parse_pool_manager(cfg)
        .ok_or_else(|| anyhow!("V4_POOL_MANAGER not set / invalid; cannot manage paper V4"))?;
    let key = match store.get_v4_pool(pool_id_str).await? {
        Some(key) if key.verify(pool_id) => key,
        Some(_) => bail!("v4_pools row failed PoolId verification"),
        None => bail!("no v4_pools row for paper V4 pool_id"),
    };
    let token: Address = pos
        .token_address
        .parse()
        .map_err(|_| anyhow!("unparseable position token_address"))?;
    ensure!(
        key.contains(token),
        "paper V4 pool does not trade position token"
    );
    let weth_is_currency0 = key
        .weth_is_currency0()
        .ok_or_else(|| anyhow!("paper V4 pool is not native/WETH-quoted on either side"))?;
    Ok(ManagerVenue::V4 {
        pool_manager,
        token,
        pool_id,
        key,
        weth_is_currency0,
        record: None,
    })
}

/// Disable new V4 entries via the existing durable `copy_allow_v4` control.
/// Shared by manager route-verification failures, watcher auto live-entry
/// failures, and confirm-approve live-entry failures. Does not engage the
/// global kill switch — exits must remain operational.
pub(crate) async fn disable_new_v4_entries(control: &ControlState, store: &Store, reason: &str) {
    match control.set_copy_allow_v4(store, false).await {
        Ok(()) => tracing::error!(
            reason,
            "disabled copy_allow_v4 after unexplained V4 failure"
        ),
        Err(e) => tracing::error!(
            reason,
            ?e,
            "failed to persist copy_allow_v4=false after V4 failure"
        ),
    }
}

/// Disable new V2 entries via the durable `copy_allow_v2` control. V2 twin of
/// [`disable_new_v4_entries`]: shared by manager route-verification failures,
/// watcher auto live-entry failures, and restart-time recon anomalies. Does not
/// engage the global kill switch — exits must remain operational.
pub(crate) async fn disable_new_v2_entries(control: &ControlState, store: &Store, reason: &str) {
    match control.set_copy_allow_v2(store, false).await {
        Ok(()) => tracing::error!(
            reason,
            "disabled copy_allow_v2 after unexplained V2 failure"
        ),
        Err(e) => tracing::error!(
            reason,
            ?e,
            "failed to persist copy_allow_v2=false after V2 failure"
        ),
    }
}

/// How often the expensive rug checks (sell re-sim + liquidity read) and the
/// quiet-period price poll run. "Every block" (100ms) is aspirational; 3s keeps
/// RPC load sane while still catching a rug within a few seconds. A later pass
/// can move this to config and tighten it.
const RUG_CHECK_INTERVAL: Duration = Duration::from_secs(3);

/// Bounded give-up for a full exit that keeps failing to fill. After a live
/// sell has reverted continuously for this long — even at the widest slippage
/// rung — the token is effectively unsellable (a true honeypot / dead market),
/// so the position is marked closed-dirty (`exit_unsellable`) rather than
/// retrying forever and spamming alerts (docs/BUGS.md #2). Any tokens remain in
/// the swapper, recoverable later via `RadarSwapper::sweepToken`.
const EXIT_GIVEUP_SECS: u64 = 120;

/// A liquidity-pull rug is flagged only when BOTH the pool's WETH balance and
/// its meme-token balance fall by more than this fraction between two rug
/// checks. Requiring both sides to drop together is what distinguishes a real
/// LP removal (both reserves leave the pool) from an ordinary large sell (WETH
/// leaves, but tokens flow IN, so the token balance rises) — the latter used
/// to false-trip a WETH-only delta and force-exit winners early (docs/BUGS.md
/// #1). Sell-pressure price moves are left to the stop-loss / trailing stop.
const LIQUIDITY_DROP_REJECT_PCT: u128 = 20;

/// B3 (2026-07-26 plan): below this remaining WETH value, a proportional
/// `LeaderSell` mirror upgrades to a full exit instead — see the dust-floor
/// comment at its one call site. Deliberately small (an order of magnitude
/// under `scout_size_wei`'s 0.02 WETH default) — this only catches the tail
/// end of a leader's multi-sell bleed-out, not ordinary partial trims.
const PROPORTIONAL_MIRROR_DUST_FLOOR_WETH: f64 = 0.001;

/// True if `curr` dropped more than `LIQUIDITY_DROP_REJECT_PCT` below `prev`.
/// Pure so the dual-balance rug discriminator is unit-testable without RPC.
fn dropped_past_threshold(prev: u128, curr: u128) -> bool {
    if prev == 0 {
        return false;
    }
    let floor = prev.saturating_mul(100 - LIQUIDITY_DROP_REJECT_PCT) / 100;
    curr < floor
}

/// B3 (2026-07-26 plan) dust floor for a proportional `LeaderSell` mirror —
/// pure so it's unit-testable without spinning up `manage_position`'s async
/// tick loop. `pct < 100` is only ever upgraded, never downgraded: a
/// remainder worth less than `PROPORTIONAL_MIRROR_DUST_FLOOR_WETH` isn't
/// worth a second sell tx's gas, so round up to a full exit instead — same
/// "prefer selling slightly more" asymmetry the plan calls for on rounding.
/// `current_price` is this tick's live mark, not the entry price: this is a
/// real-time "is what's left worth anything" check, not a PnL calculation.
fn effective_leader_sell_pct(pct: u8, pos_size_tokens: f64, current_price: f64) -> u8 {
    if pct >= 100 {
        return 100;
    }
    let remaining_value_weth = pos_size_tokens * (1.0 - pct as f64 / 100.0) * current_price;
    if remaining_value_weth < PROPORTIONAL_MIRROR_DUST_FLOOR_WETH {
        100
    } else {
        pct
    }
}

/// First deadline (unix secs) at which a position runs its expensive honeypot
/// re-sim, phase-staggered by `position_id % interval` so managers spawned in
/// the same instant (e.g. boot recovery, or a burst of entries) don't align
/// their sims on one tick and spike the RPC throughput cap. Pure for testing.
fn initial_resim_deadline(now_secs: u64, position_id: i64, interval_secs: u64) -> u64 {
    let interval = interval_secs.max(1);
    now_secs.saturating_add(position_id.unsigned_abs() % interval)
}

/// Whether the expensive honeypot re-sim should run on this rug tick: live
/// positions only, and only once its throttle deadline has passed. The caller
/// advances the deadline. Pure so the throttle is unit-testable without RPC.
fn should_resim(is_live: bool, now_secs: u64, next_resim_at: u64) -> bool {
    is_live && now_secs >= next_resim_at
}

/// Which fill engine a position's mode routes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FillSource {
    Paper,
    Live,
}

/// Which fill engine a position's mode routes to. Unknown modes default to
/// Paper (fail safe: never send real funds on a malformed mode string).
pub fn fill_source(mode: &str) -> FillSource {
    match mode {
        "live" => FillSource::Live,
        _ => FillSource::Paper,
    }
}

/// Unregisters a position's manager from the [`ManagerRegistry`] when dropped,
/// so every return path out of `manage_position` (normal close, or an early
/// `return`/`break` on a setup failure) cleans up the registration without
/// needing an explicit call at each site.
struct UnregisterGuard {
    registry: ManagerRegistry,
    position_id: i64,
}

impl Drop for UnregisterGuard {
    fn drop(&mut self) {
        self.registry.unregister(self.position_id);
    }
}

/// What the exit policy decided to do this evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum ExitAction {
    /// Keep holding; nothing to do.
    Hold,
    /// Sell `pct`% of the *current* remaining size (a TP-ladder rung), advancing
    /// `ladder_stage` to `next_stage`. Position stays open.
    SellPortion {
        pct: u8,
        reason: &'static str,
        next_stage: i32,
    },
    /// Fully exit the position with this close reason.
    SellAll { reason: &'static str },
}

/// The numbers [`decide_exit`] reasons over — a snapshot of one position at one
/// instant. `peak_price` already includes `current_price` (the caller updates
/// the high-water mark before deciding).
#[derive(Debug, Clone)]
pub struct ExitInputs {
    pub entry_price: f64,
    pub peak_price: f64,
    pub current_price: f64,
    pub ladder_stage: i32,
    pub age_secs: u64,
    /// A sell re-simulation just failed / flagged a honeypot.
    pub rug_sim_failed: bool,
    /// Pool WETH dropped sharply between checks (liquidity pull).
    pub liquidity_dropped: bool,
    /// Which policy governs the ladder/hold decision for this position — see
    /// [`ExitPolicy`]. Snapshotted onto `positions.exit_policy` at open time
    /// (migration `0016`), not looked up live, so a later leader-config edit
    /// never retroactively changes how an already-open position is managed.
    pub policy: ExitPolicy,
}

/// A position's TP/hold policy, snapshotted at open time (see
/// `Position::exit_policy`/`personal_tp_mult`/`personal_tp_pct`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExitPolicy {
    /// Today's behavior: `tp_sell_pct` at `tp1_mult`, again at `tp2_mult`,
    /// then trailing/time-decay. Every non-copytrade and `mirror`/
    /// `backstop_only` copytrade position.
    Ladder,
    /// "Personal TP, hold the rest for the leader" (2026-07-24 request):
    /// sell `tp_pct`% once price first reaches `tp_mult`x entry, one-shot,
    /// then HOLD — no tp2 rung, no trailing stop, no TP1-reinvest add. The
    /// held remainder exits only on a `ManagerCommand::LeaderSell` mirror,
    /// a rug/stop-loss safety trip, or (as a stranded-capital backstop, so a
    /// leader who never sells doesn't strand the bag forever) the same
    /// `max_hold_secs` time-decay every other position already gets.
    TpHalfHold { tp_mult: f64, tp_pct: u8 },
    /// "Genuinely exit when, and because, the leader does" (B3-0, 2026-07-26
    /// plan) — the mode `mirror` was often mistaken for, but never was: no
    /// TP1/TP2 rung, no trailing stop, ever. The position sells only on a
    /// `ManagerCommand::LeaderSell` mirror (see
    /// `LeaderConfig::uses_proportional_mirror`), a rug/stop-loss safety
    /// trip, or the same stranded-capital `max_hold_secs` time-decay backstop
    /// `TpHalfHold` already has, for the identical reason: a leader who goes
    /// silent must not strand the position forever.
    FollowLeader,
    /// Cluster-owned bags (NEO×Yoda agreement): one personal-TP rung from
    /// cluster knobs, then hold the remainder until *either* cluster wallet
    /// sells (peer dispatch via `cluster_peer_wallet`). Stop-loss is
    /// snapshotted off at open. Same time-decay backstop as `TpHalfHold`.
    ClusterHold { tp_mult: f64, tp_pct: u8 },
}

impl ExitPolicy {
    /// Build from a position's snapshotted fields. Missing/invalid
    /// `tp_half_hold` / `cluster_hold` params fail safe to [`ExitPolicy::Ladder`]
    /// rather than risk a position that never ladders and never hits a rung —
    /// a malformed snapshot should behave like today, not like a stuck hold.
    pub fn from_position(exit_policy: &str, tp_mult: Option<f64>, tp_pct: Option<i32>) -> Self {
        match (exit_policy, tp_mult, tp_pct) {
            ("tp_half_hold", Some(tp_mult), Some(tp_pct))
                if tp_mult > 1.0 && (1..=100).contains(&tp_pct) =>
            {
                ExitPolicy::TpHalfHold {
                    tp_mult,
                    tp_pct: tp_pct as u8,
                }
            }
            ("cluster_hold", Some(tp_mult), Some(tp_pct))
                if tp_mult > 1.0 && (1..=100).contains(&tp_pct) =>
            {
                ExitPolicy::ClusterHold {
                    tp_mult,
                    tp_pct: tp_pct as u8,
                }
            }
            ("follow_leader", _, _) => ExitPolicy::FollowLeader,
            _ => ExitPolicy::Ladder,
        }
    }
}

/// The exit thresholds, lifted out of `Config` so the decision is a pure
/// function of plain numbers (and trivially testable).
#[derive(Debug, Clone)]
pub struct ExitParams {
    pub tp1_mult: f64,
    pub tp2_mult: f64,
    pub tp_sell_pct: u8,
    pub trailing_drawdown_pct: u8,
    pub stop_loss_pct: u8,
    pub max_hold_secs: u64,
    /// When false, skip the global stop-loss step (per-leader / position
    /// snapshot, migration `0036`). Default true.
    pub stop_loss_enabled: bool,
}

impl ExitParams {
    pub fn from_cfg(cfg: &Config) -> Self {
        ExitParams {
            tp1_mult: cfg.tp1_mult,
            tp2_mult: cfg.tp2_mult,
            tp_sell_pct: cfg.tp_sell_pct,
            trailing_drawdown_pct: cfg.trailing_drawdown_pct,
            stop_loss_pct: cfg.stop_loss_pct,
            max_hold_secs: cfg.max_hold_secs,
            stop_loss_enabled: true,
        }
    }

    /// Apply this position's own snapshotted overrides on top of the global
    /// config (migrations `0020` / `0036`). `max_hold_secs`: leaders differ
    /// enough in typical hold time that one global ceiling either cuts a
    /// patient leader's winners short or lets a flipper's dead trades linger.
    /// `None` or a non-positive snapshot keeps the global.
    /// `stop_loss_enabled` is always taken from the position snapshot.
    pub fn with_position_overrides(mut self, pos: &Position) -> Self {
        if let Some(secs) = pos.max_hold_secs.filter(|s| *s > 0) {
            self.max_hold_secs = secs as u64;
        }
        self.stop_loss_enabled = pos.stop_loss_enabled;
        self
    }
}

/// Parameters for the TP1-continuation add — see `Config::tp1_add_reinvest_pct`'s
/// doc comment for the live-data motivation. Evaluated exactly once, inline in
/// `manage_position`'s `SellPortion` handling, gated on `next_stage == 1` (the
/// 0->1 transition, i.e. right when a TP1 rung fills) — that condition is
/// naturally one-shot with no extra state needed, since `ladder_stage` only
/// ever increases.
#[derive(Debug, Clone)]
pub struct Tp1AddParams {
    /// Fraction (0.0-1.0) of the TP1 rung's own realized WETH to reinvest.
    /// `0.0` disables the whole feature.
    pub reinvest_pct: f64,
    /// Skip the add once price has run past this multiple of entry — see the
    /// field doc comment on `Config::tp1_add_max_entry_mult`.
    pub max_entry_mult: f64,
}

impl Tp1AddParams {
    pub fn from_cfg(cfg: &Config) -> Self {
        Tp1AddParams {
            reinvest_pct: cfg.tp1_add_reinvest_pct,
            max_entry_mult: cfg.tp1_add_max_entry_mult,
        }
    }
}

/// Whether to fire the TP1-continuation add this tick. Pure — no RPC, no
/// store — so the ceiling guard is unit-testable in isolation from the
/// buy/sim machinery. `entry_price <= 0.0` is defensive only; a real position
/// always has a positive entry price.
pub fn decide_tp1_add(current_price: f64, entry_price: f64, p: &Tp1AddParams) -> bool {
    if p.reinvest_pct <= 0.0 || entry_price <= 0.0 {
        return false;
    }
    current_price < entry_price * p.max_entry_mult
}

/// The exit policy (spec §7), as a pure function. Priority order, highest
/// first: **rug watchers → stop-loss → TP ladder/personal-TP → trailing stop
/// → time decay**. At most one action per evaluation; a fast multi-x move
/// ladders one rung per tick (ticks are frequent).
///
/// The trailing stop only arms after the first TP rung (spec: "trailing 25%
/// drawdown *after 2x*") — before that, a fresh position dipping off its opening
/// print shouldn't be trailed out; the stop-loss is the floor until then.
///
/// [`ExitPolicy::TpHalfHold`] shares steps 1-2 (rug/stop-loss) and step 5
/// (time-decay backstop) with the ladder, but replaces step 3 with a single
/// one-shot personal-TP rung and skips step 4 (trailing) entirely — see that
/// variant's doc comment for why.
pub fn decide_exit(i: &ExitInputs, p: &ExitParams) -> ExitAction {
    // 1. Rug watchers — bypass the ladder entirely, get out now.
    if i.rug_sim_failed {
        return ExitAction::SellAll { reason: "rug_sim" };
    }
    if i.liquidity_dropped {
        return ExitAction::SellAll {
            reason: "rug_liquidity",
        };
    }

    // 2. Stop-loss (hard floor below entry) — skipped when the position's
    //    snapshotted `stop_loss_enabled` is false (per-leader opt-out).
    if p.stop_loss_enabled {
        let stop_price = i.entry_price * (1.0 - p.stop_loss_pct as f64 / 100.0);
        if i.current_price <= stop_price {
            return ExitAction::SellAll {
                reason: "stop_loss",
            };
        }
    }

    match i.policy {
        ExitPolicy::Ladder => decide_exit_ladder(i, p),
        ExitPolicy::TpHalfHold { tp_mult, tp_pct } => {
            decide_exit_tp_half_hold(i, p, tp_mult, tp_pct)
        }
        ExitPolicy::ClusterHold { tp_mult, tp_pct } => {
            decide_exit_cluster_hold(i, p, tp_mult, tp_pct)
        }
        ExitPolicy::FollowLeader => decide_exit_follow_leader(i, p),
    }
}

fn decide_exit_ladder(i: &ExitInputs, p: &ExitParams) -> ExitAction {
    // 3. TP ladder: one rung per stage.
    if i.ladder_stage == 0 && i.current_price >= i.entry_price * p.tp1_mult {
        return ExitAction::SellPortion {
            pct: p.tp_sell_pct,
            reason: "tp_ladder",
            next_stage: 1,
        };
    }
    if i.ladder_stage == 1 && i.current_price >= i.entry_price * p.tp2_mult {
        return ExitAction::SellPortion {
            pct: p.tp_sell_pct,
            reason: "tp_ladder",
            next_stage: 2,
        };
    }

    // 4. Trailing stop — only armed once the first rung has printed.
    if i.ladder_stage >= 1 {
        let trail_price = i.peak_price * (1.0 - p.trailing_drawdown_pct as f64 / 100.0);
        if i.current_price <= trail_price {
            return ExitAction::SellAll { reason: "trailing" };
        }
    }

    // 5. Time decay.
    if i.age_secs >= p.max_hold_secs {
        return ExitAction::SellAll {
            reason: "time_decay",
        };
    }

    ExitAction::Hold
}

/// "Personal TP, hold the rest for the leader" — see
/// [`ExitPolicy::TpHalfHold`]'s doc comment. No trailing stop and no tp2
/// rung: once the personal-TP rung has printed (`ladder_stage >= 1`), the
/// remainder only moves on `LeaderSell`, a rug/stop-loss trip (both already
/// handled above `decide_exit`'s policy dispatch), or the time-decay
/// backstop below.
fn decide_exit_tp_half_hold(
    i: &ExitInputs,
    p: &ExitParams,
    tp_mult: f64,
    tp_pct: u8,
) -> ExitAction {
    if i.ladder_stage == 0 && i.current_price >= i.entry_price * tp_mult {
        return ExitAction::SellPortion {
            pct: tp_pct,
            reason: "personal_tp",
            next_stage: 1,
        };
    }

    // Time-decay backstop (Option B, 2026-07-24): even "hold till the leader
    // exits" shouldn't strand capital forever if the leader never sells and
    // the token never rugs.
    if i.age_secs >= p.max_hold_secs {
        return ExitAction::SellAll {
            reason: "time_decay",
        };
    }

    ExitAction::Hold
}

/// Cluster bags: same personal-TP / hold shape as [`decide_exit_tp_half_hold`],
/// with knobs from cluster control (not a single leader). Stage-1 remainder
/// exits via `LeaderSell` from either wallet (peer dispatch) or time-decay.
fn decide_exit_cluster_hold(
    i: &ExitInputs,
    p: &ExitParams,
    tp_mult: f64,
    tp_pct: u8,
) -> ExitAction {
    if i.ladder_stage == 0 && i.current_price >= i.entry_price * tp_mult {
        return ExitAction::SellPortion {
            pct: tp_pct,
            reason: "personal_tp",
            next_stage: 1,
        };
    }

    if i.age_secs >= p.max_hold_secs {
        return ExitAction::SellAll {
            reason: "time_decay",
        };
    }

    ExitAction::Hold
}

/// [`ExitPolicy::FollowLeader`] (B3-0, 2026-07-26 plan): no ladder, no
/// trailing stop — literally nothing here but the stranded-capital backstop.
/// Every real exit for this policy happens above `decide_exit`'s policy
/// dispatch (rug/stop-loss) or via the `leader_sell_pct` branch in
/// `manage_position`'s tick loop (outranks this function entirely, same as
/// it does for `Ladder`/`TpHalfHold` — see that branch's comment).
fn decide_exit_follow_leader(i: &ExitInputs, p: &ExitParams) -> ExitAction {
    if i.age_secs >= p.max_hold_secs {
        return ExitAction::SellAll {
            reason: "time_decay",
        };
    }
    ExitAction::Hold
}

/// Spawn the per-position watch task. Fire-and-forget; the task persists all of
/// its own state, so nothing needs to await it. `registry` is where the
/// pipeline's confirmation-add check (Task 4.2) reaches this specific
/// position's manager — registered/unregistered inside `manage_position`.
pub fn spawn_manager(
    position: Position,
    cfg: Config,
    store: Store,
    events: broadcast::Sender<String>,
    control: Arc<ControlState>,
    registry: ManagerRegistry,
    wallet: Option<(HotWallet, NonceManager)>,
) {
    tokio::spawn(async move {
        manage_position(position, cfg, store, events, control, registry, wallet).await;
    });
}

/// The watch loop for one open position. Runs until the position closes.
async fn manage_position(
    mut pos: Position,
    cfg: Config,
    store: Store,
    events: broadcast::Sender<String>,
    control: Arc<ControlState>,
    registry: ManagerRegistry,
    wallet: Option<(HotWallet, NonceManager)>,
) {
    let venue = match resolve_manager_venue(&cfg, &store, &pos).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(
                position = pos.id,
                route_venue = %pos.route_venue,
                ?e,
                "route verification failed; leaving position open, not registering manager"
            );
            if pos.route_venue == "v4" {
                disable_new_v4_entries(
                    &control,
                    &store,
                    &format!("v4_route_verification_failed position={}", pos.id),
                )
                .await;
            }
            if pos.route_venue == "v2" {
                disable_new_v2_entries(
                    &control,
                    &store,
                    &format!("v2_route_verification_failed position={}", pos.id),
                )
                .await;
            }
            return;
        }
    };
    let rpc = pick_rpc(&cfg);
    let params = ExitParams::from_cfg(&cfg).with_position_overrides(&pos);
    let tp1_add_params = Tp1AddParams::from_cfg(&cfg);
    let exit_policy =
        ExitPolicy::from_position(&pos.exit_policy, pos.personal_tp_mult, pos.personal_tp_pct);

    // Register so `ManagerRegistry::try_send` can reach this position's
    // manager (Task 4.2). Unregistered via the guard below on every exit path
    // (normal close, or an early `break`) so a stale entry never lingers.
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<ManagerCommand>(4);
    registry.register(pos.id, cmd_tx);
    let _unregister_on_drop = UnregisterGuard {
        registry: registry.clone(),
        position_id: pos.id,
    };

    // V3: live price feed when a WS endpoint is configured. V4 has no per-pool
    // websocket subscription — marks come from PoolManager slot0 on the rug
    // tick. Never parse synthetic `v4:<pool_id>` launch strings as addresses.
    let ws_wired = !cfg.alchemy_ws.contains("REPLACE") && !cfg.alchemy_ws.is_empty();
    let mut swap_rx = match &venue {
        ManagerVenue::V3 {
            pool,
            weth_is_token0,
            ..
        } if ws_wired => {
            let (tx, rx) = tokio::sync::mpsc::channel(1024);
            tokio::spawn(chain::swaps::stream_pool_swaps(
                cfg.alchemy_ws.clone(),
                *pool,
                *weth_is_token0,
                tx,
            ));
            Some(rx)
        }
        _ => None,
    };

    let mut current_price = pos.entry_price_weth;
    let mut peak = pos.peak_price_weth.unwrap_or(pos.entry_price_weth);
    // Previous rug-tick reserves, for the dual-balance liquidity-pull check (V3).
    let mut last_weth_bal: Option<u128> = None;
    let mut last_token_bal: Option<u128> = None;
    // When a full-exit first started failing to fill (unix secs), for the
    // bounded give-up below. Cleared on any hold / successful fill.
    let mut exit_failing_since: Option<u64> = None;
    // Fire the rug alert once, not on every retry tick (docs/BUGS.md #2 spam).
    let mut rug_alerted = false;
    // Set once an admin `ForceClose` command is received; overrides the exit
    // policy so the very next tick attempts a full exit regardless of price/
    // rug state, and is replied to (see `ForceCloseOutcome`) once the
    // position actually closes (or gives up) below.
    let mut force_close_reply: Option<oneshot::Sender<ForceCloseOutcome>> = None;

    // Expensive honeypot re-sim throttle. V3: live-only via `should_resim` plus
    // dual-balance every tick. V4: no dual-reserve check; cold round-trip only
    // at `rug_resim_interval_secs` (paper and live). Phase-staggered per id.
    let is_live = matches!(fill_source(&pos.mode), FillSource::Live);
    let resim_interval = cfg
        .rug_resim_interval_secs
        .max(RUG_CHECK_INTERVAL.as_secs());
    let mut next_resim_at = initial_resim_deadline(now_secs(), pos.id, resim_interval);

    tracing::info!(
        position = pos.id,
        token = %pos.token_address,
        mode = %pos.mode,
        route_venue = %pos.route_venue,
        "position manager started"
    );

    let mut rug_tick = tokio::time::interval(RUG_CHECK_INTERVAL);
    rug_tick.tick().await; // consume the immediate first tick

    loop {
        let mut do_rug = false;
        let mut feed_ended = false;
        let mut confirm_add: Option<(u128, oneshot::Sender<bool>)> = None;
        let mut leader_sell_pct: Option<u8> = None;
        {
            // Borrow of `swap_rx` is scoped to this block so it's released
            // before we mutate `swap_rx` below.
            let recv = async {
                match swap_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                ev = recv => match ev {
                    Some(ev) => {
                        if ev.price_weth_per_token > 0.0 {
                            current_price = ev.price_weth_per_token;
                        }
                    }
                    None => feed_ended = true,
                },
                _ = rug_tick.tick() => do_rug = true,
                cmd = cmd_rx.recv() => {
                    // The sender side lives in the registry as long as this
                    // task is registered, so `None` here would mean the
                    // channel was dropped without unregistering — shouldn't
                    // happen, but harmless if it does (just never fires again).
                    match cmd {
                        Some(ManagerCommand::ConfirmAdd { weth_in_wei, reply }) => {
                            confirm_add = Some((weth_in_wei, reply));
                        }
                        Some(ManagerCommand::ForceClose { reply }) => {
                            // Replace, don't stack: a second force-close tap
                            // while one is already in flight just re-points
                            // the reply to the newer caller rather than
                            // leaking the first oneshot un-replied-to.
                            tracing::warn!(position = pos.id, token = %pos.token_address, "admin force-close requested; overriding exit policy to sell out now");
                            force_close_reply = Some(reply);
                        }
                        Some(ManagerCommand::LeaderSell { pct }) => {
                            tracing::info!(position = pos.id, token = %pos.token_address, pct, "leader sell observed; mirroring exit");
                            leader_sell_pct = Some(pct);
                        }
                        None => {}
                    }
                }
            }
        }
        if feed_ended {
            swap_rx = None;
        }
        if current_price > peak {
            peak = current_price;
        }

        // Confirmation add (Task 4.2): a real buy sim against live state,
        // folded into this position's own totals. Runs before the exit
        // decision below so a same-tick TP/rug check already sees the new
        // size. Only while still open — the pipeline already checks this via
        // `store.open_positions()` before sending the command, but the
        // manager may have closed the position in the interim (a race the
        // registry's unregister-on-drop doesn't fully close), so re-check
        // here too rather than trust the sender's snapshot.
        if let Some((weth_in_wei, reply)) = confirm_add {
            let mut add_ok = false;
            if control.is_killed() {
                // Re-check right at the point of send: the pipeline already
                // checks `control.entries_allowed()` before sending this
                // command, but that's a check-then-act race — an operator
                // engaging the kill switch between that check and this
                // dequeue must still block the buy, not let an in-flight
                // command send a live order after the kill switch was hit.
                tracing::info!(
                    position = pos.id,
                    "confirmation add skipped: kill switch engaged"
                );
            } else if pos.state == "open" {
                if let Some(fill) = do_buy(
                    &rpc,
                    &cfg,
                    &store,
                    &control,
                    pos.id,
                    &pos.mode,
                    wallet.as_ref(),
                    &venue,
                    weth_in_wei,
                    current_price,
                )
                .await
                {
                    // ConfirmAdd is always fresh capital — a scanner
                    // confirmation add or a copytrade leader-follow scale-in
                    // (B4), never TP1-continuation (that's the other
                    // add_to_position call site, below).
                    if let Err(e) = store
                        .add_to_position(pos.id, fill.tokens, fill.weth, true)
                        .await
                    {
                        tracing::warn!(
                            position = pos.id,
                            ?e,
                            "failed to persist confirmation add; skipping"
                        );
                    } else {
                        pos.size_tokens += fill.tokens;
                        pos.size_weth_in += fill.weth;
                        pos.fresh_capital_weth += fill.weth;
                        tracing::info!(position = pos.id, token = %pos.token_address, added_weth = fill.weth, new_size_weth_in = pos.size_weth_in, "confirmation add (M4 Task 4.2)");
                        broadcast_event(
                            &events,
                            &PositionEvent::ConfirmAdd {
                                position_id: pos.id,
                                token_address: pos.token_address.clone(),
                                added_tokens: fill.tokens,
                                added_weth: fill.weth,
                                new_size_tokens: pos.size_tokens,
                                new_size_weth_in: pos.size_weth_in,
                            },
                        );
                        add_ok = true;
                    }
                }
            } else {
                tracing::debug!(
                    position = pos.id,
                    "confirmation add skipped: position no longer open"
                );
            }
            // Ignore the send error: it just means the pipeline task already
            // gave up waiting (its bounded timeout elapsed) — nothing to do
            // on this side, the add itself already succeeded or failed above.
            let _ = reply.send(add_ok);
        }

        // Rug checks + quiet-period price poll only on the (throttled) rug tick.
        let mut rug_sim_failed = false;
        let mut liquidity_dropped = false;
        if do_rug {
            match &venue {
                ManagerVenue::V2 {
                    pool,
                    token,
                    weth,
                    weth_is_token0,
                    fee_bps,
                } => {
                    let route = crate::venues::RouteDescriptor::v2(
                        format!("{pool:#x}"),
                        Some(*weth_is_token0),
                        crate::venues::ResolveSource::Registry,
                    );
                    if let Some(p) =
                        crate::venues::mark_price_weth(&rpc, &route, None).await
                    {
                        if p > 0.0 {
                            current_price = p;
                            if current_price > peak {
                                peak = current_price;
                            }
                        }
                    }
                    // Dual-balance liquidity pull — same as V3 (V2 pairs hold ERC20s).
                    match tokio::try_join!(
                        chain::pool_weth_balance(&rpc, *weth, *pool),
                        chain::pool_token_balance(&rpc, *token, *pool),
                    ) {
                        Ok((weth_bal, token_bal)) => {
                            if let (Some(prev_weth), Some(prev_token)) =
                                (last_weth_bal, last_token_bal)
                            {
                                if dropped_past_threshold(prev_weth, weth_bal)
                                    && dropped_past_threshold(prev_token, token_bal)
                                {
                                    liquidity_dropped = true;
                                }
                            }
                            last_weth_bal = Some(weth_bal);
                            last_token_bal = Some(token_bal);
                        }
                        Err(e) => tracing::debug!(
                            position = pos.id,
                            ?e,
                            "v2 rug liquidity read failed; skipping this tick"
                        ),
                    }
                    if should_resim(is_live, now_secs(), next_resim_at) {
                        next_resim_at = now_secs() + resim_interval;
                        match crate::venues::simulate_v2_round_trip(crate::venues::V2SimParams {
                            rpc_url: rpc.clone(),
                            pool: *pool,
                            token: *token,
                            weth: *weth,
                            weth_is_token0: *weth_is_token0,
                            fee_bps: *fee_bps,
                            weth_in_wei: cfg.scout_size_wei,
                        })
                        .await
                        {
                            Ok(out) => {
                                if !out.sell_ok || out.haircut_bps == u64::MAX {
                                    rug_sim_failed = true;
                                }
                            }
                            Err(e) => tracing::debug!(
                                position = pos.id,
                                ?e,
                                "v2 rug re-sim errored; not treating as rug"
                            ),
                        }
                    }
                }
                ManagerVenue::V3 {
                    pool,
                    token,
                    weth,
                    weth_is_token0,
                } => {
                    if swap_rx.is_none() {
                        if let Ok(p) =
                            chain::pool_price_weth_per_token(&rpc, *pool, *weth_is_token0).await
                        {
                            if p > 0.0 {
                                current_price = p;
                                if current_price > peak {
                                    peak = current_price;
                                }
                            }
                        }
                    }
                    // Read BOTH reserves and only treat a co-drop as a liquidity pull.
                    // A real LP removal drains WETH and meme tokens together; a large
                    // organic sell drops WETH but RAISES the pool's token balance, so
                    // it no longer false-trips (docs/BUGS.md #1). Both reads must
                    // succeed for the check to be meaningful this tick.
                    match tokio::try_join!(
                        chain::pool_weth_balance(&rpc, *weth, *pool),
                        chain::pool_token_balance(&rpc, *token, *pool),
                    ) {
                        Ok((weth_bal, token_bal)) => {
                            if let (Some(prev_weth), Some(prev_token)) =
                                (last_weth_bal, last_token_bal)
                            {
                                if dropped_past_threshold(prev_weth, weth_bal)
                                    && dropped_past_threshold(prev_token, token_bal)
                                {
                                    liquidity_dropped = true;
                                }
                            }
                            last_weth_bal = Some(weth_bal);
                            last_token_bal = Some(token_bal);
                        }
                        Err(e) => tracing::debug!(
                            position = pos.id,
                            ?e,
                            "rug liquidity read failed; skipping this tick"
                        ),
                    }
                    // The honeypot re-sim is the expensive leg (a full forked V3
                    // round-trip); throttle it to `resim_interval` on live positions
                    // only.
                    if should_resim(is_live, now_secs(), next_resim_at) {
                        next_resim_at = now_secs() + resim_interval;
                        match simulate_round_trip(SimParams {
                            rpc_url: rpc.clone(),
                            pool: *pool,
                            token: *token,
                            weth: *weth,
                            weth_is_token0: *weth_is_token0,
                            weth_in_wei: cfg.scout_size_wei,
                        })
                        .await
                        {
                            Ok(out) => {
                                if !out.sell_ok || out.haircut_bps == u64::MAX {
                                    rug_sim_failed = true;
                                }
                            }
                            // A sim RPC error is transient, NOT a rug (mirrors the
                            // outcome tracker's discipline) — skip, re-check next cycle.
                            Err(e) => tracing::debug!(
                                position = pos.id,
                                ?e,
                                "rug re-sim errored; not treating as rug"
                            ),
                        }
                    }
                }
                ManagerVenue::V4 {
                    pool_manager,
                    pool_id,
                    key,
                    weth_is_currency0,
                    ..
                } => {
                    // No cheap V4 equivalent of V3's dual-balance check
                    // (PoolManager pools all pools' liquidity together).
                    tracing::debug!(
                        position = pos.id,
                        rug_liquidity_check = "unsupported_v4",
                        "V4 rug path skips dual-reserve liquidity check"
                    );
                    liquidity_dropped = false;
                    if let Ok(slot0) = pool_key::read_slot0(&rpc, *pool_manager, *pool_id).await {
                        let p = chain::weth_price_from_sqrt_price_x96(
                            slot0.sqrt_price_x96,
                            *weth_is_currency0,
                        );
                        if p > 0.0 {
                            current_price = p;
                            if current_price > peak {
                                peak = current_price;
                            }
                        }
                    }
                    // Cold exit round-trip only; RPC error ≠ rug.
                    if now_secs() >= next_resim_at {
                        next_resim_at = now_secs() + resim_interval;
                        match crate::venues::sim::simulate_v4_round_trip(
                            crate::venues::sim::V4SimParams {
                                rpc_url: rpc.clone(),
                                pool_manager: *pool_manager,
                                key: key.clone(),
                                amount_in_wei: cfg.scout_size_wei,
                            },
                        )
                        .await
                        {
                            Ok(out) => {
                                if !out.sell_ok || out.haircut_bps == u64::MAX {
                                    rug_sim_failed = true;
                                }
                            }
                            Err(e) => tracing::debug!(
                                position = pos.id,
                                ?e,
                                "v4 rug re-sim errored; not treating as rug"
                            ),
                        }
                    }
                }
            }
        }

        // Admin force-close outranks everything else, including the kill
        // switch's own exit: an operator asking for THIS position out right
        // now shouldn't wait on decide_exit's price/rug logic at all.
        // Kill switch: default is to bring the position to an exit (spec §9).
        // The "freeze instead" config flag is deferred to when it's needed.
        let action = if force_close_reply.is_some() {
            ExitAction::SellAll {
                reason: "manual_close",
            }
        } else if control.is_killed() {
            ExitAction::SellAll { reason: "kill" }
        } else if let Some(pct) = leader_sell_pct {
            // Copytrade exit mirror (`ManagerCommand::LeaderSell`) outranks
            // the normal price/rug-driven exit policy for this one tick, same
            // as force-close/kill above — the leader selling IS the signal,
            // not an input decide_exit needs to weigh. Leaves `ladder_stage`
            // untouched on a partial (it's not a TP rung); a full exit
            // (either `pct >= 100`, or B3's dust floor — see
            // `effective_leader_sell_pct`) takes the `SellAll` arm instead.
            let pct = effective_leader_sell_pct(pct, pos.size_tokens, current_price);
            if pct >= 100 {
                ExitAction::SellAll {
                    reason: "leader_sell",
                }
            } else {
                ExitAction::SellPortion {
                    pct,
                    reason: "leader_sell",
                    next_stage: pos.ladder_stage,
                }
            }
        } else {
            decide_exit(
                &ExitInputs {
                    entry_price: pos.entry_price_weth,
                    peak_price: peak,
                    current_price,
                    ladder_stage: pos.ladder_stage,
                    age_secs: now_secs().saturating_sub(pos.opened_at_unix.max(0) as u64),
                    rug_sim_failed,
                    liquidity_dropped,
                    policy: exit_policy,
                },
                &params,
            )
        };

        match action {
            ExitAction::Hold => {
                // No exit in flight this tick — reset the give-up timer.
                exit_failing_since = None;
                // Persist an advanced high-water mark on the rug cadence so the
                // trailing baseline survives a crash-recovery respawn.
                if do_rug && peak > pos.peak_price_weth.unwrap_or(0.0) {
                    pos.peak_price_weth = Some(peak);
                    persist(&store, &pos).await;
                }
            }
            ExitAction::SellPortion {
                pct,
                reason,
                next_stage,
            } => {
                let tokens_to_sell = pos.size_tokens * pct as f64 / 100.0;
                if let Some(fill) = do_sell(
                    &rpc,
                    &cfg,
                    &store,
                    pos.id,
                    &pos.mode,
                    wallet.as_ref(),
                    &venue,
                    tokens_to_sell,
                    current_price,
                )
                .await
                {
                    exit_failing_since = None;
                    pos.size_tokens = (pos.size_tokens - fill.tokens).max(0.0);
                    pos.weth_out += fill.weth;
                    pos.ladder_stage = next_stage;
                    pos.peak_price_weth = Some(peak);
                    persist(&store, &pos).await;
                    tracing::info!(position = pos.id, token = %pos.token_address, stage = next_stage, reason, weth_out = pos.weth_out, "TP ladder rung sold");
                    broadcast_event(
                        &events,
                        &PositionEvent::Laddered {
                            position_id: pos.id,
                            token_address: pos.token_address.clone(),
                            stage: next_stage,
                            sold_tokens: fill.tokens,
                            weth_received: fill.weth,
                            reason,
                        },
                    );

                    // TP1-continuation add (`Config::tp1_add_reinvest_pct`'s doc
                    // comment). One-shot by construction: `next_stage == 1` only
                    // happens on the 0->1 transition, since `ladder_stage` only
                    // ever increases. Re-checks the kill switch here too (not
                    // just relying on the outer tick) since this fires inline,
                    // mid-tick, right after the sell above — an operator
                    // engaging the kill switch must still block this buy the
                    // same way it blocks a fresh confirmation add.
                    if next_stage == 1
                        && exit_policy == ExitPolicy::Ladder
                        && !control.is_killed()
                        && decide_tp1_add(current_price, pos.entry_price_weth, &tp1_add_params)
                    {
                        let add_weth = fill.weth * tp1_add_params.reinvest_pct.clamp(0.0, 1.0);
                        let add_weth_wei = (add_weth * WEI_PER_ETHER_F64) as u128;
                        if add_weth_wei > 0 {
                            if let Some(add_fill) = do_buy(
                                &rpc,
                                &cfg,
                                &store,
                                &control,
                                pos.id,
                                &pos.mode,
                                wallet.as_ref(),
                                &venue,
                                add_weth_wei,
                                current_price,
                            )
                            .await
                            {
                                // House money, not fresh capital (see
                                // `add_to_position`'s doc comment) — deliberately
                                // `fresh: false` so this never counts toward
                                // B4's fresh-capital scale-in cap.
                                if let Err(e) = store
                                    .add_to_position(pos.id, add_fill.tokens, add_fill.weth, false)
                                    .await
                                {
                                    tracing::warn!(
                                        position = pos.id,
                                        ?e,
                                        "failed to persist TP1-continuation add; skipping"
                                    );
                                } else {
                                    pos.size_tokens += add_fill.tokens;
                                    pos.size_weth_in += add_fill.weth;
                                    tracing::info!(position = pos.id, token = %pos.token_address, added_weth = add_fill.weth, new_size_weth_in = pos.size_weth_in, "TP1-continuation add");
                                    broadcast_event(
                                        &events,
                                        &PositionEvent::Tp1Add {
                                            position_id: pos.id,
                                            token_address: pos.token_address.clone(),
                                            added_tokens: add_fill.tokens,
                                            added_weth: add_fill.weth,
                                            new_size_tokens: pos.size_tokens,
                                            new_size_weth_in: pos.size_weth_in,
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
            }
            ExitAction::SellAll { reason } => {
                let is_rug = reason == "rug_sim" || reason == "rug_liquidity";
                // Alert once per position, not on every retry tick: a stuck
                // exit used to re-broadcast this continuously (docs/BUGS.md #2).
                if is_rug && !rug_alerted {
                    rug_alerted = true;
                    tracing::warn!(position = pos.id, token = %pos.token_address, reason, "rug watcher tripped; full exit");
                    broadcast_event(
                        &events,
                        &PositionEvent::RugTriggered {
                            position_id: pos.id,
                            token_address: pos.token_address.clone(),
                            reason,
                        },
                    );
                }
                if let Some(fill) = do_sell(
                    &rpc,
                    &cfg,
                    &store,
                    pos.id,
                    &pos.mode,
                    wallet.as_ref(),
                    &venue,
                    pos.size_tokens,
                    current_price,
                )
                .await
                {
                    // (No give-up reset needed: this path closes the position
                    // and breaks out of the loop below.)
                    pos.weth_out += fill.weth;
                    pos.size_tokens = 0.0;
                    pos.state = "closed".to_string();
                    pos.close_reason = Some(reason.to_string());
                    pos.peak_price_weth = Some(peak);
                    persist(&store, &pos).await;
                    let pnl = pos.weth_out - pos.size_weth_in;
                    tracing::info!(position = pos.id, token = %pos.token_address, reason, weth_out = pos.weth_out, size_weth_in = pos.size_weth_in, pnl_weth = pnl, "position closed");
                    broadcast_event(
                        &events,
                        &PositionEvent::Exited {
                            position_id: pos.id,
                            token_address: pos.token_address.clone(),
                            reason,
                            weth_out: pos.weth_out,
                            size_weth_in: pos.size_weth_in,
                            pnl_weth: pnl,
                        },
                    );
                    if let Some(reply) = force_close_reply.take() {
                        let _ = reply.send(ForceCloseOutcome::Closed {
                            weth_out: pos.weth_out,
                            pnl_weth: pnl,
                        });
                    }
                    break;
                }
                // Fill failed (transient RPC, or unsellable even at the widest
                // slippage rung). Stay open and retry next tick, but bound the
                // retrying: if we've been unable to exit for EXIT_GIVEUP_SECS
                // straight, the token is effectively dead — mark the position
                // closed-dirty rather than retrying (and re-alerting) forever
                // (docs/BUGS.md #2). Tokens stay in the swapper, recoverable
                // via sweepToken.
                let now = now_secs();
                let since = *exit_failing_since.get_or_insert(now);
                if now.saturating_sub(since) >= EXIT_GIVEUP_SECS {
                    pos.state = "closed".to_string();
                    pos.close_reason = Some("exit_unsellable".to_string());
                    pos.peak_price_weth = Some(peak);
                    persist(&store, &pos).await;
                    let pnl = pos.weth_out - pos.size_weth_in;
                    tracing::error!(position = pos.id, token = %pos.token_address, orig_reason = reason, weth_out = pos.weth_out, size_weth_in = pos.size_weth_in, pnl_weth = pnl, "position closed-dirty: unsellable after {EXIT_GIVEUP_SECS}s of failed exits (tokens remain in swapper, sweepable)");
                    broadcast_event(
                        &events,
                        &PositionEvent::Exited {
                            position_id: pos.id,
                            token_address: pos.token_address.clone(),
                            reason: "exit_unsellable",
                            weth_out: pos.weth_out,
                            size_weth_in: pos.size_weth_in,
                            pnl_weth: pnl,
                        },
                    );
                    if let Some(reply) = force_close_reply.take() {
                        let _ = reply.send(ForceCloseOutcome::GaveUp {
                            weth_out: pos.weth_out,
                        });
                    }
                    break;
                }
            }
        }
    }
}

/// Base units per whole token, assuming 18 decimals (the same assumption
/// `chain`/`executor`/`paper` all already make).
const WEI_PER_ETHER_F64: f64 = 1e18;

/// Cap a live sell at what venue custody actually holds on-chain, never at
/// what the position record says it should hold. `tokens_to_sell` (and the
/// `pos.size_tokens` it's derived from) traces back to a buy's pre-send
/// mark-derived ESTIMATE (see `executor::execute_buy`'s doc comment) — a
/// fee-on-transfer / tax token can land meaningfully fewer tokens than that
/// estimate. Selling the estimate anyway trips the token contract's own
/// balance check (a "SafeMath: subtraction overflow"-style revert) before the
/// tx even broadcasts — observed firsthand during the M3 live milestone gate.
///
/// `custody` is the venue swapper address (V3 or V4) — callers resolve it via
/// [`super::route::PositionRoute::custody_address`] (or the configured V3
/// swapper for the legacy V3 live sell path).
///
/// Returns `min(requested, 99.9% of the real balance)`, clamped at 0. The
/// 0.1% margin guards against `execute_sell`'s own f64<->wei round-trip
/// rounding up by a wei-scale sliver relative to the exact on-chain balance
/// (balances can carry ~25 significant digits; f64 only holds ~15-17).
/// Trade-off, accepted deliberately: even a perfectly-matching sell is always
/// shaved by that same 0.1%, so a live position's exit can leave a
/// sub-0.1% sliver of dust behind in custody rather than selling to
/// exactly zero — negligible in value, and recoverable later via
/// `RadarSwapper::sweepToken` if it ever matters.
async fn cap_to_onchain_balance(
    rpc: &str,
    token: Address,
    custody: Address,
    requested: f64,
) -> anyhow::Result<f64> {
    let actual = super::token_balance_at(rpc, token, custody).await?;
    Ok(clamp_sell_amount(requested, actual))
}

/// Pure clamping math for `cap_to_onchain_balance`, split out so it's
/// unit-testable without an RPC call.
fn clamp_sell_amount(requested: f64, actual_onchain: f64) -> f64 {
    requested.min(actual_onchain * 0.999).max(0.0)
}

/// Cold-gate authorization for a live V4 scale-in (ConfirmAdd / TP1-add).
/// Returns sim `tokens_out` as `expected_tokens_wei` for min_out derivation
/// when the shared actionable rule clears; otherwise a named refuse reason.
/// Persisted fill still comes from the live receipt — never from this sim.
fn v4_scale_in_gate(sim: &crate::venues::V4SimOutput) -> Result<u128, &'static str> {
    let tokens = sim.tokens_out.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETHER_F64;
    if !buy_fill_is_actionable(sim.buy_ok, sim.sell_ok, sim.haircut_bps, tokens) {
        return Err("v4_scale_in_not_actionable");
    }
    u128::try_from(sim.tokens_out).map_err(|_| "v4_scale_in_tokens_overflow")
}

/// Refuse reason when a Live V4 fresh-capital add (ConfirmAdd / TP1-add /
/// `do_buy`) must not spend while `copy_allow_v4=false`. V3 and paper paths
/// are unaffected; sell / LeaderSell / ForceClose never consult this.
fn v4_live_add_halt_reason(
    control: &ControlState,
    mode: &str,
    venue: &ManagerVenue,
) -> Option<&'static str> {
    match (fill_source(mode), venue) {
        (FillSource::Live, ManagerVenue::V4 { .. }) if !control.copy_allow_v4() => {
            Some("v4_disabled")
        }
        (FillSource::Live, ManagerVenue::V2 { .. }) if !control.copy_allow_v2() => {
            Some("v2_disabled")
        }
        _ => None,
    }
}

/// Execute a buy (paper sim or live send, routed by `mode` + venue) and record
/// the order. Returns the fill only on a genuine, non-zero-token fill — unlike
/// [`do_sell`], a failed/honeypot buy attempt isn't useful to the caller (both
/// call sites just fold the fill into an already-open position via
/// `Store::add_to_position`), so `None` covers both "errored" and "sim
/// reports unsellable/zero tokens" uniformly; either way the caller skips.
/// Shared by the confirmation-add (Task 4.2) and TP1-continuation-add paths.
///
/// Live V4 ConfirmAdd / TP1-add re-auths through a cold
/// [`simulate_v4_round_trip`] before `execute_v4_buy` — never sends on a
/// stored plan + mark estimate alone. Paper V4 adds keep simulated fills.
///
/// Paper-opened positions never take the live path (`fill_source` + mode).
///
/// Fresh-capital halt: Live V4 adds refuse when `!control.copy_allow_v4()`
/// (same durable switch as first enter). Sells are unaffected.
#[allow(clippy::too_many_arguments)]
async fn do_buy(
    rpc: &str,
    cfg: &Config,
    store: &Store,
    control: &ControlState,
    position_id: i64,
    mode: &str,
    wallet: Option<&(HotWallet, NonceManager)>,
    venue: &ManagerVenue,
    weth_in_wei: u128,
    _mark_price: f64,
) -> Option<Fill> {
    if let Some(reason) = v4_live_add_halt_reason(control, mode, venue) {
        tracing::info!(
            position = position_id,
            reason,
            "live V4 add skipped: copy_allow_v4 halt"
        );
        return None;
    }
    let result = match (fill_source(mode), venue) {
        (
            FillSource::Live,
            ManagerVenue::V2 {
                pool,
                token,
                weth_is_token0,
                fee_bps,
                ..
            },
        ) => {
            let (hw, nonce) = wallet.expect("live position without a wallet");
            execute_v2_buy(
                cfg,
                hw,
                nonce,
                *pool,
                *token,
                *weth_is_token0,
                *fee_bps,
                weth_in_wei,
            )
            .await
        }
        (
            FillSource::Live,
            ManagerVenue::V3 {
                pool,
                token,
                weth_is_token0,
                ..
            },
        ) => {
            let (hw, nonce) = wallet.expect("live position without a wallet");
            execute_buy(cfg, hw, nonce, *pool, *token, *weth_is_token0, weth_in_wei).await
        }
        (
            FillSource::Live,
            ManagerVenue::V4 {
                pool_manager,
                key,
                record,
                ..
            },
        ) => {
            let (hw, nonce) = wallet.expect("live position without a wallet");
            let Some(record) = record.as_ref() else {
                tracing::error!(
                    position = position_id,
                    "live V4 buy refused: missing verified route plan"
                );
                return None;
            };
            // Re-auth through the same cold gate boundary as watcher entry:
            // round-trip sim must be actionable before any live scale-in send.
            let sim = match crate::venues::simulate_v4_round_trip(crate::venues::V4SimParams {
                rpc_url: rpc.to_string(),
                pool_manager: *pool_manager,
                key: key.clone(),
                amount_in_wei: weth_in_wei,
            })
            .await
            {
                Ok(sim) => sim,
                Err(e) => {
                    tracing::info!(
                        position = position_id,
                        reason = "v4_scale_in_sim_error",
                        ?e,
                        "live V4 scale-in skipped: cold gate sim errored"
                    );
                    return None;
                }
            };
            let expected_tokens_wei = match v4_scale_in_gate(&sim) {
                Ok(wei) => wei,
                Err(reason) => {
                    tracing::info!(
                        position = position_id,
                        reason,
                        haircut_bps = sim.haircut_bps,
                        buy_ok = sim.buy_ok,
                        sell_ok = sim.sell_ok,
                        "live V4 scale-in skipped: cold gate refused"
                    );
                    return None;
                }
            };
            execute_v4_buy(
                cfg,
                hw,
                nonce,
                &record.plan,
                weth_in_wei,
                expected_tokens_wei,
            )
            .await
        }
        (FillSource::Paper, ManagerVenue::V2 { .. }) => {
            // V2 ships live-only (no paper fill path). Scale-in on a paper V2
            // position is unreachable in production; refuse closed.
            tracing::error!(
                position = position_id,
                "paper V2 buy refused: V2 is live-only"
            );
            return None;
        }
        (
            FillSource::Paper,
            ManagerVenue::V3 {
                pool,
                token,
                weth,
                weth_is_token0,
            },
        ) => simulate_paper_buy(rpc, *pool, *token, *weth, *weth_is_token0, weth_in_wei).await,
        (
            FillSource::Paper,
            ManagerVenue::V4 {
                pool_manager,
                token,
                key,
                ..
            },
        ) => simulate_paper_buy_v4(rpc, *pool_manager, key, *token, weth_in_wei).await,
    };
    match result {
        Ok(fill) if fill.ok && fill.tokens > 0.0 => {
            let order = NewOrder {
                position_id,
                side: "buy".into(),
                mode: mode.to_string(),
                tx_hash: fill.tx_hash.clone(),
                status: "filled".into(),
                weth_amount: Some(fill.weth),
                token_amount: Some(fill.tokens),
                fill_price_weth: Some(fill.price_weth_per_token),
                slippage_bps_used: Some(fill.haircut_bps.min(i64::MAX as u64) as i64),
                error: None,
                gas_weth: fill.gas_weth,
            };
            if let Err(e) = store.record_order(&order).await {
                tracing::warn!(
                    position = position_id,
                    ?e,
                    "failed to record add-on buy order"
                );
            }
            Some(fill)
        }
        Ok(_) => {
            tracing::info!(
                position = position_id,
                "add-on buy sim reports unsellable/zero tokens; skipping"
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                position = position_id,
                ?e,
                "add-on buy sim/send errored; skipping"
            );
            None
        }
    }
}

/// Execute a sell (paper sim or live send, routed by `mode` + venue) and record
/// the order. Returns the fill, or `None` if the sim/send errored (caller retries
/// next tick). A `ok=false` fill (honeypot) is still returned — for a rug exit
/// we record the (zero-proceeds) attempt.
///
/// Paper-opened positions never exit live (`fill_source` + mode).
#[allow(clippy::too_many_arguments)]
async fn do_sell(
    rpc: &str,
    cfg: &Config,
    store: &Store,
    position_id: i64,
    mode: &str,
    wallet: Option<&(HotWallet, NonceManager)>,
    venue: &ManagerVenue,
    tokens_to_sell: f64,
    mark_price: f64,
) -> Option<Fill> {
    let result = match (fill_source(mode), venue) {
        (
            FillSource::Live,
            ManagerVenue::V2 {
                pool,
                token,
                weth_is_token0,
                fee_bps,
                ..
            },
        ) => {
            let (hw, nonce) = wallet.expect("live position without a wallet");
            let amount = async {
                let custody: Address = cfg
                    .swapper_v2_address
                    .parse()
                    .map_err(|_| anyhow!("SWAPPER_V2_ADDRESS not set / invalid"))?;
                cap_to_onchain_balance(rpc, *token, custody, tokens_to_sell).await
            }
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(position = position_id, ?e, "failed to read on-chain balance before live v2 sell; proceeding with the recorded size");
                tokens_to_sell
            });
            execute_v2_sell(
                cfg,
                hw,
                nonce,
                *pool,
                *token,
                *weth_is_token0,
                *fee_bps,
                amount,
            )
            .await
        }
        (
            FillSource::Live,
            ManagerVenue::V3 {
                pool,
                token,
                weth_is_token0,
                ..
            },
        ) => {
            let (hw, nonce) = wallet.expect("live position without a wallet");
            let amount = async {
                let custody: Address = cfg
                    .swapper_address
                    .parse()
                    .map_err(|_| anyhow!("SWAPPER_ADDRESS not set / invalid"))?;
                cap_to_onchain_balance(rpc, *token, custody, tokens_to_sell).await
            }
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(position = position_id, ?e, "failed to read on-chain balance before live sell; proceeding with the recorded size (may revert on a fee-on-transfer token)");
                tokens_to_sell
            });
            execute_sell(cfg, hw, nonce, *pool, *token, *weth_is_token0, amount).await
        }
        (FillSource::Live, ManagerVenue::V4 { record, .. }) => {
            let (hw, nonce) = wallet.expect("live position without a wallet");
            let Some(record) = record.as_ref() else {
                tracing::error!(
                    position = position_id,
                    "live V4 sell refused: missing verified route plan (paper-opened must never exit live)"
                );
                return None;
            };
            let sell_plan = record.plan.reversed();
            let expected_native_wei = if mark_price > 0.0 {
                (tokens_to_sell * mark_price * WEI_PER_ETHER_F64) as u128
            } else {
                0
            };
            execute_v4_sell(
                cfg,
                hw,
                nonce,
                &sell_plan,
                tokens_to_sell,
                expected_native_wei,
            )
            .await
        }
        (
            FillSource::Paper,
            ManagerVenue::V2 { .. },
        ) => {
            tracing::error!(
                position = position_id,
                "paper V2 sell refused: V2 is live-only"
            );
            return None;
        }
        (
            FillSource::Paper,
            ManagerVenue::V3 {
                pool,
                token,
                weth,
                weth_is_token0,
            },
        ) => {
            simulate_paper_sell(
                rpc,
                cfg,
                *pool,
                *token,
                *weth,
                *weth_is_token0,
                tokens_to_sell,
            )
            .await
        }
        (
            FillSource::Paper,
            ManagerVenue::V4 {
                pool_manager,
                token,
                pool_id,
                key,
                ..
            },
        ) => {
            simulate_paper_sell_v4(
                rpc,
                cfg,
                *pool_manager,
                *pool_id,
                key,
                *token,
                tokens_to_sell,
            )
            .await
        }
    };
    match result {
        Ok(fill) => {
            let order = NewOrder {
                position_id,
                side: "sell".into(),
                mode: mode.to_string(),
                tx_hash: fill.tx_hash.clone(),
                status: if fill.ok {
                    "filled".into()
                } else {
                    "failed".into()
                },
                weth_amount: Some(fill.weth),
                token_amount: Some(fill.tokens),
                fill_price_weth: Some(fill.price_weth_per_token),
                slippage_bps_used: Some(fill.haircut_bps.min(i64::MAX as u64) as i64),
                error: if fill.ok {
                    None
                } else {
                    Some("sim/send reports token unsellable or reverted".into())
                },
                gas_weth: fill.gas_weth,
            };
            if let Err(e) = store.record_order(&order).await {
                tracing::warn!(position = position_id, ?e, "failed to record sell order");
            }
            Some(fill)
        }
        Err(e) => {
            tracing::warn!(
                position = position_id,
                ?e,
                "sell sim/send errored; will retry next tick"
            );
            None
        }
    }
}

/// Persist the position's current mutable state synchronously (spec §9).
async fn persist(store: &Store, pos: &Position) {
    let update = PositionUpdate {
        id: pos.id,
        state: pos.state.clone(),
        size_tokens: pos.size_tokens,
        weth_out: pos.weth_out,
        peak_price_weth: pos.peak_price_weth,
        ladder_stage: pos.ladder_stage,
        close_reason: pos.close_reason.clone(),
    };
    if let Err(e) = store.update_position_state(&update).await {
        tracing::error!(
            position = pos.id,
            ?e,
            "failed to persist position state transition"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> ExitParams {
        ExitParams {
            tp1_mult: 2.0,
            tp2_mult: 3.0,
            tp_sell_pct: 25,
            trailing_drawdown_pct: 25,
            stop_loss_pct: 40,
            max_hold_secs: 21_600,
            stop_loss_enabled: true,
        }
    }

    fn inputs() -> ExitInputs {
        ExitInputs {
            entry_price: 1.0,
            peak_price: 1.0,
            current_price: 1.0,
            ladder_stage: 0,
            age_secs: 0,
            rug_sim_failed: false,
            liquidity_dropped: false,
            policy: ExitPolicy::Ladder,
        }
    }

    #[test]
    fn holds_when_flat_and_fresh() {
        assert_eq!(decide_exit(&inputs(), &params()), ExitAction::Hold);
    }

    // ---- TP1-continuation add (`Config::tp1_add_reinvest_pct`) -------------

    fn tp1_add_params() -> Tp1AddParams {
        Tp1AddParams {
            reinvest_pct: 0.5,
            max_entry_mult: 2.7,
        }
    }

    #[test]
    fn tp1_add_disabled_by_default() {
        // `reinvest_pct: 0.0` disables it regardless of price.
        let p = Tp1AddParams {
            reinvest_pct: 0.0,
            ..tp1_add_params()
        };
        assert!(!decide_tp1_add(2.0, 1.0, &p));
    }

    #[test]
    fn tp1_add_fires_right_at_the_tp1_print() {
        // Entry 1.0, price just hit 2.0 (tp1) — well under the 2.7x ceiling.
        assert!(decide_tp1_add(2.0, 1.0, &tp1_add_params()));
    }

    #[test]
    fn tp1_add_skips_once_past_the_ceiling() {
        // Not enough room left before tp2 (3.0) for the added tranche to earn
        // its own profit.
        assert!(!decide_tp1_add(2.7, 1.0, &tp1_add_params()));
        assert!(!decide_tp1_add(2.9, 1.0, &tp1_add_params()));
    }

    #[test]
    fn tp1_add_enters_just_under_the_ceiling() {
        assert!(decide_tp1_add(2.69, 1.0, &tp1_add_params()));
    }

    #[test]
    fn tp1_add_never_fires_with_zero_or_negative_entry_price() {
        // Defensive only — a real position always has a positive entry price.
        assert!(!decide_tp1_add(2.0, 0.0, &tp1_add_params()));
        assert!(!decide_tp1_add(2.0, -1.0, &tp1_add_params()));
    }

    #[test]
    fn resim_never_runs_for_paper() {
        // Paper positions must never spend RPC on the honeypot re-sim, no
        // matter how far past the deadline — their exit-time sell sim covers it.
        assert!(!should_resim(false, 1_000_000, 0));
        assert!(!should_resim(false, u64::MAX, 0));
    }

    #[test]
    fn resim_gated_by_deadline_for_live() {
        // Live: only once the deadline has passed (inclusive), not before.
        assert!(!should_resim(true, 99, 100));
        assert!(should_resim(true, 100, 100));
        assert!(should_resim(true, 101, 100));
    }

    #[test]
    fn resim_deadline_is_staggered_by_position_id() {
        // Same spawn instant, different ids -> different first-fire phases
        // within [now, now+interval), flattening the CU/s burst.
        let now = 1_000u64;
        let interval = 30u64;
        assert_eq!(initial_resim_deadline(now, 0, interval), 1_000);
        assert_eq!(initial_resim_deadline(now, 30, interval), 1_000); // wraps
        assert_eq!(initial_resim_deadline(now, 31, interval), 1_001);
        assert_eq!(initial_resim_deadline(now, 7, interval), 1_007);
        // Deadline always lands strictly inside one interval of `now`.
        for id in 0..200i64 {
            let d = initial_resim_deadline(now, id, interval);
            assert!(d >= now && d < now + interval);
        }
    }

    #[test]
    fn resim_deadline_handles_zero_interval() {
        // A misconfigured 0 must not divide-by-zero; clamps to 1.
        assert_eq!(initial_resim_deadline(500, 3, 0), 500);
    }

    #[test]
    fn tp1_sells_a_rung_at_2x_from_stage_0() {
        let i = ExitInputs {
            current_price: 2.0,
            peak_price: 2.0,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellPortion {
                pct: 25,
                reason: "tp_ladder",
                next_stage: 1
            }
        );
    }

    #[test]
    fn tp2_sells_a_rung_at_3x_from_stage_1() {
        let i = ExitInputs {
            current_price: 3.0,
            peak_price: 3.0,
            ladder_stage: 1,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellPortion {
                pct: 25,
                reason: "tp_ladder",
                next_stage: 2
            }
        );
    }

    #[test]
    fn no_second_rung_at_stage_0_even_past_3x() {
        // At stage 0, a straight jump past 3x still only sells the first rung
        // (one rung per tick). Verifies stage gating.
        let i = ExitInputs {
            current_price: 3.5,
            peak_price: 3.5,
            ladder_stage: 0,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellPortion {
                pct: 25,
                reason: "tp_ladder",
                next_stage: 1
            }
        );
    }

    #[test]
    fn stop_loss_fires_at_minus_40pct() {
        let i = ExitInputs {
            current_price: 0.6,
            peak_price: 1.0,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellAll {
                reason: "stop_loss"
            }
        );
    }

    #[test]
    fn stop_loss_skipped_when_disabled() {
        let i = ExitInputs {
            current_price: 0.6,
            peak_price: 1.0,
            ..inputs()
        };
        let mut p = params();
        p.stop_loss_enabled = false;
        assert_eq!(decide_exit(&i, &p), ExitAction::Hold);
    }

    #[test]
    fn rug_still_fires_when_stop_loss_disabled() {
        let i = ExitInputs {
            current_price: 0.6,
            peak_price: 1.0,
            liquidity_dropped: true,
            ..inputs()
        };
        let mut p = params();
        p.stop_loss_enabled = false;
        assert_eq!(
            decide_exit(&i, &p),
            ExitAction::SellAll {
                reason: "rug_liquidity"
            }
        );
    }

    #[test]
    fn position_snapshot_disables_stop_loss() {
        let mut pos = position_with_max_hold(None);
        pos.stop_loss_enabled = false;
        let p = params().with_position_overrides(&pos);
        assert!(!p.stop_loss_enabled);
    }

    #[test]
    fn trailing_stop_is_disarmed_before_the_first_rung() {
        // Stage 0: a 25% drawdown from peak must NOT trail out (only stop-loss
        // applies pre-ladder). 1.5 is -25% off a 2.0 peak but only -25% off
        // entry too, above the -40% stop.
        let i = ExitInputs {
            entry_price: 1.0,
            peak_price: 2.0,
            current_price: 1.5,
            ladder_stage: 0,
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &params()), ExitAction::Hold);
    }

    #[test]
    fn trailing_stop_arms_after_the_first_rung() {
        // Stage 1, peak 2.8 (below the 3x tp2 rung so that doesn't fire),
        // drawn down 25% to 2.0 (trail price = 2.1) → trail out.
        let i = ExitInputs {
            entry_price: 1.0,
            peak_price: 2.8,
            current_price: 2.0,
            ladder_stage: 1,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellAll { reason: "trailing" }
        );
    }

    #[test]
    fn time_decay_fires_at_max_hold() {
        let i = ExitInputs {
            age_secs: 21_600,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellAll {
                reason: "time_decay"
            }
        );
    }

    #[test]
    fn rug_sim_beats_everything_including_a_tp_rung() {
        // Price is at 2x (would ladder) but a rug sim failed → immediate full exit.
        let i = ExitInputs {
            current_price: 2.0,
            peak_price: 2.0,
            rug_sim_failed: true,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellAll { reason: "rug_sim" }
        );
    }

    #[test]
    fn liquidity_pull_beats_stop_loss() {
        // Both a liquidity pull and a stop-loss condition hold; rug wins.
        let i = ExitInputs {
            current_price: 0.5,
            peak_price: 1.0,
            liquidity_dropped: true,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellAll {
                reason: "rug_liquidity"
            }
        );
    }

    // ---- Personal TP / hold-for-leader (`ExitPolicy::TpHalfHold`) ----------

    fn half_hold() -> ExitPolicy {
        ExitPolicy::TpHalfHold {
            tp_mult: 2.0,
            tp_pct: 50,
        }
    }

    #[test]
    fn tp_half_hold_sells_half_at_2x_from_stage_0() {
        let i = ExitInputs {
            current_price: 2.0,
            peak_price: 2.0,
            policy: half_hold(),
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellPortion {
                pct: 50,
                reason: "personal_tp",
                next_stage: 1
            }
        );
    }

    #[test]
    fn tp_half_hold_never_ladders_a_second_rung() {
        // Stage 1 (already took the personal-TP half) sitting at 10x — the
        // ladder policy would fire tp2 here, but half-hold must not.
        let i = ExitInputs {
            current_price: 10.0,
            peak_price: 10.0,
            ladder_stage: 1,
            policy: half_hold(),
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &params()), ExitAction::Hold);
    }

    #[test]
    fn tp_half_hold_ignores_trailing_after_the_rung() {
        // Same drawdown that trails the ladder policy out (see
        // `trailing_stop_arms_after_the_first_rung`) must just Hold here.
        let i = ExitInputs {
            entry_price: 1.0,
            peak_price: 2.8,
            current_price: 2.0,
            ladder_stage: 1,
            policy: half_hold(),
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &params()), ExitAction::Hold);
    }

    #[test]
    fn tp_half_hold_still_respects_stop_loss_and_rug() {
        let stop = ExitInputs {
            current_price: 0.6,
            peak_price: 1.0,
            policy: half_hold(),
            ..inputs()
        };
        assert_eq!(
            decide_exit(&stop, &params()),
            ExitAction::SellAll {
                reason: "stop_loss"
            }
        );

        let rug = ExitInputs {
            current_price: 2.0,
            peak_price: 2.0,
            rug_sim_failed: true,
            policy: half_hold(),
            ..inputs()
        };
        assert_eq!(
            decide_exit(&rug, &params()),
            ExitAction::SellAll { reason: "rug_sim" }
        );
    }

    #[test]
    fn tp_half_hold_still_time_decays_as_a_stranded_capital_backstop() {
        let i = ExitInputs {
            age_secs: 21_600,
            policy: half_hold(),
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellAll {
                reason: "time_decay"
            }
        );
    }

    #[test]
    fn exit_policy_from_position_parses_tp_half_hold() {
        assert_eq!(
            ExitPolicy::from_position("tp_half_hold", Some(2.0), Some(50)),
            ExitPolicy::TpHalfHold {
                tp_mult: 2.0,
                tp_pct: 50
            }
        );
    }

    #[test]
    fn exit_policy_from_position_defaults_to_ladder() {
        assert_eq!(
            ExitPolicy::from_position("ladder", None, None),
            ExitPolicy::Ladder
        );
        // Malformed/missing tp_half_hold params fail safe to Ladder.
        assert_eq!(
            ExitPolicy::from_position("tp_half_hold", None, Some(50)),
            ExitPolicy::Ladder
        );
        assert_eq!(
            ExitPolicy::from_position("tp_half_hold", Some(2.0), Some(150)),
            ExitPolicy::Ladder
        );
        assert_eq!(
            ExitPolicy::from_position("tp_half_hold", Some(0.5), Some(50)),
            ExitPolicy::Ladder
        );
    }

    #[test]
    fn exit_policy_from_position_parses_follow_leader() {
        // Unlike tp_half_hold, follow_leader needs no extra params.
        assert_eq!(
            ExitPolicy::from_position("follow_leader", None, None),
            ExitPolicy::FollowLeader
        );
    }

    // ---- Cluster hold (`ExitPolicy::ClusterHold`) --------------------------

    fn cluster_hold() -> ExitPolicy {
        ExitPolicy::ClusterHold {
            tp_mult: 3.0,
            tp_pct: 30,
        }
    }

    #[test]
    fn cluster_hold_sells_30pct_at_3x_from_stage_0() {
        let i = ExitInputs {
            current_price: 3.0,
            peak_price: 3.0,
            policy: cluster_hold(),
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellPortion {
                pct: 30,
                reason: "personal_tp",
                next_stage: 1
            }
        );
    }

    #[test]
    fn cluster_hold_does_not_ladder_below_3x() {
        let i = ExitInputs {
            current_price: 2.9,
            peak_price: 2.9,
            policy: cluster_hold(),
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &params()), ExitAction::Hold);
    }

    #[test]
    fn cluster_hold_never_ladders_a_second_rung() {
        let i = ExitInputs {
            current_price: 5.0,
            peak_price: 5.0,
            ladder_stage: 1,
            policy: cluster_hold(),
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &params()), ExitAction::Hold);
    }

    #[test]
    fn cluster_hold_ignores_trailing_after_tp() {
        let i = ExitInputs {
            entry_price: 1.0,
            peak_price: 5.0,
            current_price: 3.5,
            ladder_stage: 1,
            policy: cluster_hold(),
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &params()), ExitAction::Hold);
    }

    #[test]
    fn cluster_hold_time_decays_as_stranded_capital_backstop() {
        let i = ExitInputs {
            age_secs: 28_801,
            ladder_stage: 1,
            policy: cluster_hold(),
            ..inputs()
        };
        let mut p = params();
        p.max_hold_secs = 28_800;
        assert_eq!(
            decide_exit(&i, &p),
            ExitAction::SellAll {
                reason: "time_decay"
            }
        );
    }

    #[test]
    fn cluster_hold_still_rugs() {
        let i = ExitInputs {
            current_price: 0.01,
            peak_price: 1.0,
            rug_sim_failed: true,
            policy: cluster_hold(),
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellAll { reason: "rug_sim" }
        );
    }

    #[test]
    fn exit_policy_from_position_parses_cluster_hold() {
        assert_eq!(
            ExitPolicy::from_position("cluster_hold", Some(3.0), Some(30)),
            ExitPolicy::ClusterHold {
                tp_mult: 3.0,
                tp_pct: 30
            }
        );
    }

    #[test]
    fn exit_policy_cluster_hold_bad_params_fall_safe_to_ladder() {
        assert_eq!(
            ExitPolicy::from_position("cluster_hold", None, Some(30)),
            ExitPolicy::Ladder
        );
        assert_eq!(
            ExitPolicy::from_position("cluster_hold", Some(0.5), Some(30)),
            ExitPolicy::Ladder
        );
        assert_eq!(
            ExitPolicy::from_position("cluster_hold", Some(3.0), Some(150)),
            ExitPolicy::Ladder
        );
    }

    // ---- Genuine leader-only exit (`ExitPolicy::FollowLeader`, B3-0) -------

    #[test]
    fn follow_leader_never_ladders_no_matter_how_far_price_runs() {
        // The exact input that fires tp1 under Ladder and personal_tp under
        // TpHalfHold must just Hold here — follow_leader has no TP concept
        // at all, by design (B3-0: "our own ladder does not run at all").
        let i = ExitInputs {
            current_price: 100.0,
            peak_price: 100.0,
            policy: ExitPolicy::FollowLeader,
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &params()), ExitAction::Hold);
    }

    #[test]
    fn follow_leader_ignores_trailing_stop() {
        let i = ExitInputs {
            entry_price: 1.0,
            peak_price: 2.8,
            current_price: 2.0, // would trail-stop the ladder from stage 1
            ladder_stage: 1,
            policy: ExitPolicy::FollowLeader,
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &params()), ExitAction::Hold);
    }

    #[test]
    fn follow_leader_still_respects_stop_loss_and_rug() {
        let stop = ExitInputs {
            current_price: 0.6,
            peak_price: 1.0,
            policy: ExitPolicy::FollowLeader,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&stop, &params()),
            ExitAction::SellAll {
                reason: "stop_loss"
            }
        );

        let rug = ExitInputs {
            current_price: 2.0,
            peak_price: 2.0,
            liquidity_dropped: true,
            policy: ExitPolicy::FollowLeader,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&rug, &params()),
            ExitAction::SellAll {
                reason: "rug_liquidity"
            }
        );
    }

    #[test]
    fn follow_leader_still_time_decays_as_a_stranded_capital_backstop() {
        // Same stranded-capital rationale as TpHalfHold's own backstop test
        // — a leader who never sells must not strand this forever either.
        let i = ExitInputs {
            age_secs: 21_600,
            policy: ExitPolicy::FollowLeader,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &params()),
            ExitAction::SellAll {
                reason: "time_decay"
            }
        );
    }

    // ---- Per-leader time-decay override (migration `0020`) ------------------

    fn position_with_max_hold(max_hold_secs: Option<i32>) -> Position {
        Position {
            id: 1,
            token_address: "0xtoken".into(),
            mode: "paper".into(),
            state: "open".into(),
            entry_price_weth: 1.0,
            size_tokens: 1.0,
            size_weth_in: 1.0,
            weth_out: 0.0,
            peak_price_weth: Some(1.0),
            ladder_stage: 0,
            close_reason: None,
            opened_at_unix: 0,
            exit_policy: "ladder".into(),
            personal_tp_mult: None,
            personal_tp_pct: None,
            route_venue: "v3".into(),
            max_hold_secs,
            stop_loss_enabled: true,
            fresh_capital_weth: 1.0,
            pool_id: None,
            route_plan_json: None,
        }
    }

    #[test]
    fn position_snapshot_overrides_the_global_time_decay() {
        let p = params().with_position_overrides(&position_with_max_hold(Some(5_400)));
        assert_eq!(p.max_hold_secs, 5_400);
    }

    #[test]
    fn absent_or_invalid_snapshot_keeps_the_global_time_decay() {
        let global = params().max_hold_secs;
        assert_eq!(
            params()
                .with_position_overrides(&position_with_max_hold(None))
                .max_hold_secs,
            global,
            "every non-copytrade position and unconfigured leader stays on the global"
        );
        // A non-positive snapshot would otherwise mean "decay immediately".
        assert_eq!(
            params()
                .with_position_overrides(&position_with_max_hold(Some(0)))
                .max_hold_secs,
            global
        );
        assert_eq!(
            params()
                .with_position_overrides(&position_with_max_hold(Some(-60)))
                .max_hold_secs,
            global
        );
    }

    #[test]
    fn overridden_time_decay_fires_at_the_leaders_own_ceiling() {
        let p = params().with_position_overrides(&position_with_max_hold(Some(600)));
        // Flat position, past the leader's ceiling but well inside the global.
        let i = ExitInputs {
            age_secs: 601,
            ..inputs()
        };
        assert_eq!(
            decide_exit(&i, &p),
            ExitAction::SellAll {
                reason: "time_decay"
            }
        );
        // One second short of it still holds.
        let i = ExitInputs {
            age_secs: 599,
            ..inputs()
        };
        assert_eq!(decide_exit(&i, &p), ExitAction::Hold);
    }

    #[test]
    fn fill_source_follows_position_mode() {
        assert_eq!(fill_source("paper"), FillSource::Paper);
        assert_eq!(fill_source("live"), FillSource::Live);
        assert_eq!(fill_source("anything-else"), FillSource::Paper); // safe default
    }

    #[test]
    fn clamp_passes_through_when_balance_comfortably_covers_the_request() {
        // Real balance well above what's requested (the healthy, no-fee case).
        assert_eq!(clamp_sell_amount(100.0, 200.0), 100.0);
    }

    #[test]
    fn clamp_shaves_a_fee_on_transfer_shortfall_down_to_the_real_balance() {
        // Requested amount traces back to a buy estimate; a tax token means
        // the swapper actually holds less than that. Never oversell.
        let clamped = clamp_sell_amount(100.0, 95.0);
        assert!(clamped <= 95.0);
        assert!(clamped > 94.0); // still selling essentially all of it
    }

    #[test]
    fn clamp_never_exceeds_999_permille_of_actual_balance() {
        // Even a perfectly-matching request is shaved by the safety margin,
        // guarding against execute_sell's own f64<->wei round-trip.
        let clamped = clamp_sell_amount(100.0, 100.0);
        assert!(clamped < 100.0);
        assert!((clamped - 99.9).abs() < 1e-9);
    }

    #[test]
    fn clamp_floors_at_zero_when_theres_nothing_left_to_sell() {
        assert_eq!(clamp_sell_amount(100.0, 0.0), 0.0);
    }

    #[test]
    fn dropped_past_threshold_fires_only_past_the_reject_pct() {
        // -28% is past the 20% floor; -19% is not (docs/BUGS.md #1 numbers).
        assert!(dropped_past_threshold(100, 72));
        assert!(!dropped_past_threshold(100, 81));
        // Exactly at the floor (80) is not "past" it.
        assert!(!dropped_past_threshold(100, 80));
        // A zero previous reading can't establish a drop.
        assert!(!dropped_past_threshold(0, 0));
    }

    #[test]
    fn liquidity_pull_needs_both_reserves_to_co_drop() {
        // Real LP pull: both WETH and tokens drained → flagged.
        let weth_pull = dropped_past_threshold(100, 60);
        let token_pull = dropped_past_threshold(2_000_000, 1_000_000);
        assert!(weth_pull && token_pull);

        // Large organic sell: WETH drops sharply but the pool GAINS tokens
        // (they flow in), so the token side never drops → NOT flagged. This is
        // the #293 false-positive case the old WETH-only check tripped on.
        let weth_dropped = dropped_past_threshold(100, 72);
        let token_dropped = dropped_past_threshold(2_000_000, 2_400_000);
        assert!(weth_dropped && !token_dropped);
        assert!(!(weth_dropped && token_dropped));
    }

    // ---- B3 proportional-mirror dust floor ---------------------------------

    #[test]
    fn full_mirror_pct_passes_through_unchanged() {
        assert_eq!(effective_leader_sell_pct(100, 1000.0, 1.0), 100);
    }

    #[test]
    fn proportional_mirror_with_healthy_remainder_passes_through() {
        // 50% of 1000 tokens at 1 WETH/token leaves 500 WETH of remainder —
        // nowhere near the dust floor.
        assert_eq!(effective_leader_sell_pct(50, 1000.0, 1.0), 50);
    }

    #[test]
    fn proportional_mirror_upgrades_to_full_exit_below_the_dust_floor() {
        // 99% of 1.0 token at 1.0 WETH/token leaves 0.01 WETH of remainder —
        // above PROPORTIONAL_MIRROR_DUST_FLOOR_WETH (0.001), so it stays 99.
        assert_eq!(effective_leader_sell_pct(99, 1.0, 1.0), 99);
        // Same shape but the remainder (0.0001 WETH) is now below the floor
        // — upgrades to a full exit rather than leaving an unsellable-in-
        // practice tail.
        assert_eq!(effective_leader_sell_pct(99, 0.01, 1.0), 100);
    }

    #[test]
    fn proportional_mirror_dust_floor_is_price_aware() {
        // Same token remainder, but the price has collapsed enough that the
        // remaining value is dust in WETH terms even though the *token*
        // count is not tiny — the floor is a value check, not a token-count
        // check.
        assert_eq!(effective_leader_sell_pct(10, 1000.0, 0.0000001), 100);
    }

    // ---- V4 shared-registry command routing (Task 7) -----------------------

    #[test]
    fn v4_position_registers_by_id_and_receives_leader_sell_and_force_close() {
        let registry = ManagerRegistry::new();
        let (tx, mut rx) = mpsc::channel(4);
        let v4_id = 42_i64;
        registry.register(v4_id, tx);

        assert!(registry.try_send(v4_id, ManagerCommand::LeaderSell { pct: 50 }));
        let (reply_tx, _reply_rx) = oneshot::channel();
        assert!(registry.try_send(v4_id, ManagerCommand::ForceClose { reply: reply_tx }));

        assert!(matches!(
            rx.try_recv(),
            Ok(ManagerCommand::LeaderSell { pct: 50 })
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(ManagerCommand::ForceClose { .. })
        ));

        registry.unregister(v4_id);
        assert!(
            !registry.try_send(v4_id, ManagerCommand::LeaderSell { pct: 100 }),
            "unregistered V4 manager must not receive commands"
        );
    }

    #[test]
    fn v4_and_v3_same_token_positions_do_not_collide_in_registry() {
        // Copytrade can hold the same token on V3 and V4 under different
        // position ids — commands must address the id, never the token.
        let registry = ManagerRegistry::new();
        let (tx_v4, mut rx_v4) = mpsc::channel(1);
        let (tx_v3, mut rx_v3) = mpsc::channel(1);
        let v4_id = 100_i64;
        let v3_id = 200_i64;
        registry.register(v4_id, tx_v4);
        registry.register(v3_id, tx_v3);

        assert!(registry.try_send(v4_id, ManagerCommand::LeaderSell { pct: 100 }));
        assert!(matches!(
            rx_v4.try_recv(),
            Ok(ManagerCommand::LeaderSell { pct: 100 })
        ));
        assert!(
            rx_v3.try_recv().is_err(),
            "V3 same-token sibling must not see the V4 LeaderSell"
        );

        let (reply_tx, _reply_rx) = oneshot::channel();
        assert!(registry.try_send(v3_id, ManagerCommand::ForceClose { reply: reply_tx }));
        assert!(matches!(
            rx_v3.try_recv(),
            Ok(ManagerCommand::ForceClose { .. })
        ));
        assert!(rx_v4.try_recv().is_err());
    }

    /// Task 10: full command lifecycle for one V4 id — partial sell, remainder,
    /// ForceClose, then restart/re-register still receives ForceClose.
    /// Halt↔manager co-assertion lives in
    /// `v4_halt_leaves_open_managers_reachable_for_exits` (this test does not
    /// flip `copy_allow_v4`).
    #[test]
    fn v4_lifecycle_partial_remainder_force_close_and_reregister() {
        let registry = ManagerRegistry::new();
        let (tx, mut rx) = mpsc::channel(8);
        let v4_id = 42_i64;
        registry.register(v4_id, tx);

        assert!(registry.try_send(v4_id, ManagerCommand::LeaderSell { pct: 40 }));
        assert!(matches!(
            rx.try_recv(),
            Ok(ManagerCommand::LeaderSell { pct: 40 })
        ));
        assert!(registry.try_send(v4_id, ManagerCommand::LeaderSell { pct: 100 }));
        assert!(matches!(
            rx.try_recv(),
            Ok(ManagerCommand::LeaderSell { pct: 100 })
        ));

        let (reply_tx, _reply_rx) = oneshot::channel();
        assert!(registry.try_send(v4_id, ManagerCommand::ForceClose { reply: reply_tx }));
        assert!(matches!(
            rx.try_recv(),
            Ok(ManagerCommand::ForceClose { .. })
        ));

        // Recover/restart: unregister then re-register the same durable id.
        registry.unregister(v4_id);
        assert!(!registry.try_send(v4_id, ManagerCommand::LeaderSell { pct: 100 }));

        let (tx2, mut rx2) = mpsc::channel(2);
        registry.register(v4_id, tx2);
        let (reply_tx, mut reply_rx) = oneshot::channel();
        assert!(registry.try_send(v4_id, ManagerCommand::ForceClose { reply: reply_tx }));
        match rx2.try_recv() {
            Ok(ManagerCommand::ForceClose { reply }) => {
                let _ = reply.send(ForceCloseOutcome::Closed {
                    weth_out: 0.01,
                    pnl_weth: -0.001,
                });
            }
            other => panic!("expected ForceClose after re-register, got {other:?}"),
        }
        assert!(matches!(
            reply_rx.try_recv(),
            Ok(ForceCloseOutcome::Closed { .. })
        ));
    }

    /// Task 10 Important #4 + Critical fix: new-entry halt flips
    /// `copy_allow_v4=false` only — it must not unregister open managers, and
    /// capital enter (`ensure_v4_live_entries_allowed`) must refuse while
    /// LeaderSell / ForceClose stay deliverable.
    #[test]
    fn v4_halt_leaves_open_managers_reachable_for_exits() {
        use crate::control::ExecMode;

        let control = ControlState::new(ExecMode::Auto, false);
        control.set_copy_allow_v4_for_test(true);
        assert!(control.copy_allow_v4());
        assert!(control.entries_allowed());
        assert!(super::super::ensure_v4_live_entries_allowed(&control).is_ok());

        let registry = ManagerRegistry::new();
        let (tx, mut rx) = mpsc::channel(4);
        let v4_id = 77_i64;
        registry.register(v4_id, tx);

        // Simulate `disable_new_v4_entries` / halt path: durable allow=false,
        // no `registry.unregister`.
        control.set_copy_allow_v4_for_test(false);
        assert!(
            !control.copy_allow_v4(),
            "halt must refuse new V4 observe/entry via copy_allow_v4=false"
        );
        assert!(
            control.entries_allowed(),
            "V4 entry halt must not engage the global kill switch"
        );
        assert!(
            super::super::ensure_v4_live_entries_allowed(&control).is_err(),
            "capital path must refuse when copy_allow_v4=false"
        );

        assert!(registry.try_send(v4_id, ManagerCommand::LeaderSell { pct: 50 }));
        assert!(matches!(
            rx.try_recv(),
            Ok(ManagerCommand::LeaderSell { pct: 50 })
        ));
        // ConfirmAdd still delivers on the registry (manager/do_buy refuses
        // the spend via v4_live_add_halt_reason); exits stay up too.
        let (add_tx, _add_rx) = oneshot::channel();
        assert!(registry.try_send(
            v4_id,
            ManagerCommand::ConfirmAdd {
                weth_in_wei: 1,
                reply: add_tx,
            }
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(ManagerCommand::ConfirmAdd { .. })
        ));
        let (reply_tx, _reply_rx) = oneshot::channel();
        assert!(registry.try_send(v4_id, ManagerCommand::ForceClose { reply: reply_tx }));
        assert!(matches!(
            rx.try_recv(),
            Ok(ManagerCommand::ForceClose { .. })
        ));
    }

    #[test]
    fn paper_mode_never_routes_to_live_fill_source() {
        // Global constraint: a position opened paper must never exit live.
        assert_eq!(fill_source("paper"), FillSource::Paper);
        assert_ne!(fill_source("paper"), FillSource::Live);
    }

    // ---- Live V4 scale-in cold gate (Task 7 Important fix) -----------------

    fn actionable_v4_sim(tokens_out_wei: u128) -> crate::venues::V4SimOutput {
        crate::venues::V4SimOutput {
            buy_ok: true,
            sell_ok: true,
            tokens_out: alloy::primitives::U256::from(tokens_out_wei),
            native_back: alloy::primitives::U256::from(tokens_out_wei / 2),
            haircut_bps: 250,
            failure: None,
        }
    }

    #[test]
    fn v4_scale_in_gate_authorizes_actionable_round_trip() {
        // 1e18 base units = 1.0 whole token — above MIN_FILL_TOKENS.
        let sim = actionable_v4_sim(1_000_000_000_000_000_000);
        assert_eq!(v4_scale_in_gate(&sim), Ok(1_000_000_000_000_000_000));
    }

    #[test]
    fn v4_scale_in_gate_refuses_failed_legs_honeypot_and_dust() {
        let mut sim = actionable_v4_sim(1_000_000_000_000_000_000);
        sim.buy_ok = false;
        assert_eq!(v4_scale_in_gate(&sim), Err("v4_scale_in_not_actionable"));

        let mut sim = actionable_v4_sim(1_000_000_000_000_000_000);
        sim.sell_ok = false;
        assert_eq!(v4_scale_in_gate(&sim), Err("v4_scale_in_not_actionable"));

        let mut sim = actionable_v4_sim(1_000_000_000_000_000_000);
        sim.haircut_bps = u64::MAX;
        assert_eq!(v4_scale_in_gate(&sim), Err("v4_scale_in_not_actionable"));

        // Dust: ~3e-11 whole tokens (same floor as buy_fill_is_actionable).
        let sim = actionable_v4_sim(30_491);
        assert_eq!(v4_scale_in_gate(&sim), Err("v4_scale_in_not_actionable"));
    }

    #[test]
    fn v4_live_add_halt_refuses_when_copy_allow_v4_false() {
        use crate::control::ExecMode;

        let control = ControlState::new(ExecMode::Auto, false);
        let venue = ManagerVenue::V4 {
            pool_manager: Address::ZERO,
            token: Address::ZERO,
            pool_id: B256::ZERO,
            key: PoolKey {
                currency0: "0x0000000000000000000000000000000000000000".into(),
                currency1: "0x1111111111111111111111111111111111111111".into(),
                fee: 0,
                tick_spacing: 200,
                hooks: "0x0000000000000000000000000000000000000000".into(),
            },
            weth_is_currency0: true,
            record: None,
        };
        let v3 = ManagerVenue::V3 {
            pool: Address::ZERO,
            token: Address::ZERO,
            weth: Address::ZERO,
            weth_is_token0: true,
        };

        control.set_copy_allow_v4_for_test(false);
        assert_eq!(
            v4_live_add_halt_reason(&control, "live", &venue),
            Some("v4_disabled")
        );
        // Paper V4 and live V3 are not gated by copy_allow_v4 here.
        assert_eq!(v4_live_add_halt_reason(&control, "paper", &venue), None);
        assert_eq!(v4_live_add_halt_reason(&control, "live", &v3), None);

        control.set_copy_allow_v4_for_test(true);
        assert_eq!(v4_live_add_halt_reason(&control, "live", &venue), None);
    }
}
