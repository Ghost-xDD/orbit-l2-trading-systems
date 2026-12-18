//! Scout entry logic (Milestone 4, Task 4.1).
//!
//! The entry *decision* is a pure function of the checkpoint score, the token's
//! age, and how far its price has run from the launch baseline — deterministic
//! and unit-tested with no RPC, exactly like `manager::decide_exit`. The
//! pipeline feeds it real numbers and, on `Enter`, opens a paper position via
//! the same `execution::paper_enter` path the manual hook uses.
//!
//! Deviations from the plan's original Task 4.1, recorded in that plan's
//! "Amendments" decision record (2026-07-12):
//! - **No funding-diversity gate** (decision 7). Funding diversity already feeds
//!   the score (M2, weight 10); a hard entry gate on it was dropped in favor of
//!   *recording* `funding_sources` at entry time (persisted on the position) so
//!   a later calibration can decide empirically whether low-diversity entries
//!   underperform, rather than assuming it.
//! - **Staleness cutoff re-anchored 4x -> 10x** (decision 8). The first burn-in
//!   showed the >4x-from-launch bucket *outperformed* (+37% avg vs +15%), so a
//!   4x gate would have deleted real profit. 10x is a pure tail-risk stop
//!   against a pathological entry (e.g. a restart-delayed checkpoint landing on
//!   a vertical chart), not a signal filter.

use crate::config::Config;

/// Everything [`decide_entry`] reasons over: a snapshot of one launch at one
/// scoring checkpoint.
#[derive(Debug, Clone)]
pub struct EntryInputs {
    /// This checkpoint's opportunity score.
    pub score: i32,
    /// Seconds since launch (from the metrics accumulator snapshot).
    pub age_secs: u64,
    /// Current price / launch-price baseline. `None` when the launch has no
    /// usable baseline yet (no positive-price swap observed, or a pre-baseline
    /// launch): the multiple guard is then skipped rather than blocking entry —
    /// "we can't tell how far it ran" is not itself a reason to veto a strong
    /// score, and the age guard still applies.
    pub entry_multiple: Option<f64>,
    /// Buyer velocity at this checkpoint (buyers/min, from the score snapshot).
    /// Feeds the frenzy tail-guard: an extreme rate on a brand-new token flags a
    /// bundled/bot-swarmed launch (empirically the honeypot/unsellable bucket).
    pub buyers_per_min: f64,
    /// Market cap at this checkpoint, in WETH (`last_price_weth *
    /// launches.total_supply`). `None` when either input isn't available yet
    /// (no swap-derived price, or the `total_supply` RPC read failed/hasn't
    /// landed) — the gate is skipped rather than treated as a failure, same
    /// convention as `entry_multiple`. Feeds the entry-MC floor tail-guard
    /// (`docs/EDGE-ANALYSIS.md` §13).
    pub mc_weth: Option<f64>,
}

/// Entry thresholds, lifted out of `Config` so the decision is a pure function
/// of plain numbers (and trivially testable).
#[derive(Debug, Clone)]
pub struct EntryParams {
    /// Minimum checkpoint score to enter. Reuses `paper_auto_min_score` (55,
    /// burn-in-calibrated) — the same threshold the crude pre-M4 auto-entry used.
    pub min_score: i32,
    /// Reject entries whose price has already run past this multiple of the
    /// launch baseline (tail-risk stop; see module docs / decision 8).
    pub max_entry_multiple: f64,
    /// Reject entries on launches older than this (seconds). Redundant in normal
    /// operation — the scoring window ends at 300s — but free insurance against a
    /// delayed checkpoint.
    pub max_age_secs: u64,
    /// Reject entries whose buyer velocity exceeds this (buyers/min). Tail-risk
    /// frenzy veto against bundled/bot-swarmed launches (honeypot risk); `0.0`
    /// disables it. See `Config::entry_max_buyers_per_min`.
    pub max_buyers_per_min: f64,
    /// Reject entries whose market cap (WETH) is below this floor — rug-density
    /// tail-guard, not a signal (`docs/EDGE-ANALYSIS.md` §13); `0.0` disables
    /// it. See `Config::entry_min_mc_weth`.
    pub min_mc_weth: f64,
}

impl EntryParams {
    pub fn from_cfg(cfg: &Config) -> Self {
        EntryParams {
            min_score: cfg.paper_auto_min_score,
            max_entry_multiple: cfg.entry_max_multiple,
            max_age_secs: cfg.entry_max_age_secs,
            max_buyers_per_min: cfg.entry_max_buyers_per_min,
            min_mc_weth: cfg.entry_min_mc_weth,
        }
    }
}

/// What the entry policy decided this checkpoint.
#[derive(Debug, Clone, PartialEq)]
pub enum EntryDecision {
    /// Signal is good — open a scout. (Stateful gates — mode, kill switch,
    /// concurrency cap, already-open, exposure limits — are enforced by the
    /// caller, not here; this is purely the per-launch signal.)
    Enter,
    /// Don't enter, with a stable reason string for logging/telemetry.
    Skip(&'static str),
}

/// Convert a wei amount (`u128`, as `Config` stores sizes/limits) to WETH
/// (ether-denominated `f64`, as positions are accounted). Matches the
/// `Position` unit convention (see `types.rs`): wei precision isn't needed for
/// position/exposure accounting.
pub fn wei_to_weth(wei: u128) -> f64 {
    wei as f64 / 1e18
}

/// A snapshot of current exposure at the moment a new entry is considered. All
/// amounts are WETH-denominated `f64` (ether). "At risk" is remaining cost
/// basis: `size_weth_in - weth_out` summed over open positions (what we'd lose
/// if they all went to zero from here).
#[derive(Debug, Clone)]
pub struct ExposureSnapshot {
    /// Number of currently-open positions.
    pub open_count: u32,
    /// Remaining cost basis across all open positions.
    pub total_at_risk_weth: f64,
    /// Remaining cost basis for *this* token's open positions (0 when none).
    pub token_at_risk_weth: f64,
    /// Net realized PnL over the trailing breaker window (from closed
    /// positions). Negative = net loss; the breaker trips on a big enough loss.
    pub realized_pnl_window_weth: f64,
}

/// Exposure limits (from `Config`, converted to WETH), enforced at entry (M4
/// Task 4.3). The concurrency cap lives here too so every entry gate is one call.
#[derive(Debug, Clone)]
pub struct ExposureLimits {
    pub max_concurrent: u32,
    pub max_total_at_risk_weth: f64,
    pub per_token_max_weth: f64,
    /// Positive magnitude: entries halt once realized loss in the window reaches
    /// this much (i.e. `realized_pnl_window_weth <= -daily_loss_breaker_weth`).
    pub daily_loss_breaker_weth: f64,
}

impl ExposureLimits {
    pub fn from_cfg(cfg: &Config) -> Self {
        ExposureLimits {
            max_concurrent: cfg.max_concurrent_positions,
            max_total_at_risk_weth: wei_to_weth(cfg.max_total_at_risk_wei),
            per_token_max_weth: wei_to_weth(cfg.per_token_max_wei),
            daily_loss_breaker_weth: wei_to_weth(cfg.daily_loss_breaker_wei),
        }
    }

    /// A7 (2026-07-26 copytrade-paper-to-live plan): read per-entry from the
    /// live `ControlState`, not once at boot from `Config` — so a dashboard
    /// edit to a cap takes effect on the very next entry, no restart. Each
    /// field falls back to `cfg`'s boot-time value when the operator hasn't
    /// overridden it (`ControlState::risk_limits()`'s `None` fields) — `cfg`
    /// remains the seed and the "reset to default" target, exactly as
    /// `from_cfg` computes it.
    pub fn from_control(control: &crate::control::ControlState, cfg: &Config) -> Self {
        let o = control.risk_limits();
        let d = Self::from_cfg(cfg);
        ExposureLimits {
            max_concurrent: o.max_concurrent_positions.unwrap_or(d.max_concurrent),
            max_total_at_risk_weth: o.max_total_at_risk_weth.unwrap_or(d.max_total_at_risk_weth),
            per_token_max_weth: o.per_token_max_weth.unwrap_or(d.per_token_max_weth),
            daily_loss_breaker_weth: o
                .daily_loss_breaker_weth
                .unwrap_or(d.daily_loss_breaker_weth),
        }
    }
}

/// Can a new entry of `new_size_weth` be admitted under the exposure limits?
/// Pure. Checked *after* the signal (`decide_entry`) says enter, and *after*
/// the fire-once / not-already-open stateful checks in the caller. Order of
/// checks is the escalation order: hard structural caps first (concurrency),
/// then the risk breaker, then the size ceilings.
pub fn check_exposure(
    new_size_weth: f64,
    s: &ExposureSnapshot,
    l: &ExposureLimits,
) -> EntryDecision {
    if s.open_count >= l.max_concurrent {
        return EntryDecision::Skip("exposure: at max concurrent positions");
    }
    if s.realized_pnl_window_weth <= -l.daily_loss_breaker_weth {
        return EntryDecision::Skip("exposure: daily loss breaker tripped");
    }
    if s.total_at_risk_weth + new_size_weth > l.max_total_at_risk_weth {
        return EntryDecision::Skip("exposure: over max total at risk");
    }
    if s.token_at_risk_weth + new_size_weth > l.per_token_max_weth {
        return EntryDecision::Skip("exposure: over per-token cap");
    }
    EntryDecision::Enter
}

/// Exposure gate for a *scale-in* — a leader's repeat buy folding into a
/// position we already hold for that (leader, token) pair — as opposed to
/// [`check_exposure`]'s brand-new entry. Pure, same inputs.
///
/// Deliberately drops two of the four checks:
/// - **`max_concurrent`**: a scale-in opens no new position, so the
///   concurrency cap is not the relevant resource.
/// - **`per_token_max`**: this is the cap that made scale-ins impossible in
///   practice. Sized for a *single* clip (Reljoo: 0.0156 size vs a 0.018
///   cap), it rejected every add on the token as "over per-token cap", so a
///   leader averaging into a runner across four buys left us riding 1x while
///   they rode 4x. B4's fresh-capital multiple (`scale_in_max_mult`, checked
///   in `scale_into_open_position`) is the intended ceiling on adds and is
///   strictly per-(position, leader-size) — a tighter, better-shaped bound
///   than a flat per-token WETH cap.
///
/// The two checks that survive are the ones that still mean something for new
/// capital going out the door: the loss breaker (stop adding while we're
/// bleeding) and total-at-risk (the house-wide ceiling). Note the consequence
/// of keeping total-at-risk: a single conviction token scaling to
/// `scale_in_max_mult` clips can consume a large share of the total budget,
/// which is the intended trade — concentration follows the leader's own.
pub fn check_scale_in_exposure(
    new_size_weth: f64,
    s: &ExposureSnapshot,
    l: &ExposureLimits,
) -> EntryDecision {
    if s.realized_pnl_window_weth <= -l.daily_loss_breaker_weth {
        return EntryDecision::Skip("exposure: daily loss breaker tripped");
    }
    if s.total_at_risk_weth + new_size_weth > l.max_total_at_risk_weth {
        return EntryDecision::Skip("exposure: over max total at risk");
    }
    EntryDecision::Enter
}

// ---- Confirmation add (Task 4.2) -------------------------------------------

/// The confirmation-add window, in seconds since launch: "T+2-5min while
/// scout open" from the plan. Reuses the pipeline's existing checkpoint
/// schedule (30/60/120/300s cumulative) rather than adding new checkpoints —
/// the 120s and 300s checkpoints both fall inside this window.
pub const CONFIRM_WINDOW_START_SECS: u64 = 120;
pub const CONFIRM_WINDOW_END_SECS: u64 = 300;

/// Everything [`decide_confirm_add`] reasons over: the current checkpoint vs.
/// the snapshot taken at scout-entry time. "No exit trigger fired" (the
/// plan's fourth condition) is deliberately NOT modeled here — the caller
/// checks it by confirming the position is still `state='open'` in the store,
/// since that's a stateful fact about the position, not a signal derivable
/// from a score snapshot.
#[derive(Debug, Clone)]
pub struct ConfirmInputs {
    pub score: i32,
    /// Seconds since launch at this checkpoint.
    pub age_secs: u64,
    pub buyers_per_min_now: f64,
    pub buyers_per_min_at_entry: f64,
    /// `None` when concentration wasn't measurable at that checkpoint (e.g.
    /// funding/holder data unresolved) — see the `_ => {}` fallback below.
    pub top10_pct_now: Option<f64>,
    pub top10_pct_at_entry: Option<f64>,
}

/// Thresholds for [`decide_confirm_add`], lifted out of `Config` like
/// [`EntryParams`].
#[derive(Debug, Clone)]
pub struct ConfirmParams {
    pub min_score: i32,
    pub window_start_secs: u64,
    pub window_end_secs: u64,
}

impl ConfirmParams {
    pub fn from_cfg(cfg: &Config) -> Self {
        ConfirmParams {
            min_score: cfg.paper_auto_min_score,
            window_start_secs: CONFIRM_WINDOW_START_SECS,
            window_end_secs: CONFIRM_WINDOW_END_SECS,
        }
    }
}

/// The confirmation-add signal (Task 4.2): while a scout stays open, add to
/// it once if, at a checkpoint inside the T+2-5min window, the score is still
/// qualifying, buyer velocity has *accelerated* since entry, and concentration
/// has *fallen* since entry (when measurable). Pure — no RPC, no store access;
/// the caller checks "still open" and applies exposure limits separately.
pub fn decide_confirm_add(i: &ConfirmInputs, p: &ConfirmParams) -> EntryDecision {
    if i.age_secs < p.window_start_secs || i.age_secs > p.window_end_secs {
        return EntryDecision::Skip("outside confirmation window");
    }
    if i.score < p.min_score {
        return EntryDecision::Skip("score below threshold");
    }
    if i.buyers_per_min_now <= i.buyers_per_min_at_entry {
        return EntryDecision::Skip("buyer acceleration not positive");
    }
    match (i.top10_pct_now, i.top10_pct_at_entry) {
        // Concentration actually rose (or held) since entry — the crowd is
        // consolidating, not diversifying. Veto.
        (Some(now), Some(entry)) if now >= entry => {
            return EntryDecision::Skip("concentration not falling");
        }
        // Both measured and falling: fine. Either side unmeasured: this
        // signal simply can't be evaluated — don't veto on missing data
        // (mirrors `decide_entry`'s no-baseline handling).
        _ => {}
    }
    EntryDecision::Enter
}

/// The scout-entry signal (spec §6, amended per decisions 7–8). Pure: no RPC,
/// no funding-diversity gate, staleness as a tail-risk stop only.
pub fn decide_entry(i: &EntryInputs, p: &EntryParams) -> EntryDecision {
    // Primary signal first: the score. Checked before the staleness guards so a
    // dud reports the score reason rather than a coincidental staleness one.
    if i.score < p.min_score {
        return EntryDecision::Skip("score below threshold");
    }
    // Tail-risk staleness guards (decision 8): age, then price run-up. Both are
    // vetoes on an otherwise-qualifying score, not signals in their own right.
    if i.age_secs > p.max_age_secs {
        return EntryDecision::Skip("stale: launch too old");
    }
    if let Some(m) = i.entry_multiple {
        if m > p.max_entry_multiple {
            return EntryDecision::Skip("stale: price ran too far from launch");
        }
    }
    // Frenzy tail-guard: an extreme buyer rate on a brand-new launch is the
    // signature of a bundled / bot-swarmed pump that empirically ends up
    // unsellable (honeypot/claw-back). A loose veto, not a signal — `0.0`
    // disables it. See `Config::entry_max_buyers_per_min`.
    if p.max_buyers_per_min > 0.0 && i.buyers_per_min > p.max_buyers_per_min {
        return EntryDecision::Skip("frenzy: buyer velocity above cap (honeypot risk)");
    }
    // Entry-MC floor (docs/EDGE-ANALYSIS.md §13): a rug-density tail-guard, not
    // a signal — `0.0` disables it. Missing MC data doesn't veto (same
    // convention as `entry_multiple`'s missing-baseline case above): "we don't
    // know the MC yet" is not itself a reason to reject an otherwise-qualifying
    // score.
    if p.min_mc_weth > 0.0 {
        if let Some(mc) = i.mc_weth {
            if mc < p.min_mc_weth {
                return EntryDecision::Skip("thin: market cap below floor (rug-density risk)");
            }
        }
    }
    EntryDecision::Enter
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> EntryParams {
        EntryParams {
            min_score: 55,
            max_entry_multiple: 10.0,
            max_age_secs: 600,
            max_buyers_per_min: 120.0,
            min_mc_weth: 0.0,
        }
    }

    fn inputs() -> EntryInputs {
        EntryInputs {
            score: 60,
            age_secs: 30,
            entry_multiple: Some(1.5),
            buyers_per_min: 40.0,
            mc_weth: Some(5.0),
        }
    }

    #[test]
    fn enters_on_a_fresh_high_score_launch() {
        assert_eq!(decide_entry(&inputs(), &params()), EntryDecision::Enter);
    }

    #[test]
    fn skips_when_score_below_threshold() {
        let i = EntryInputs {
            score: 54,
            ..inputs()
        };
        assert_eq!(
            decide_entry(&i, &params()),
            EntryDecision::Skip("score below threshold")
        );
    }

    #[test]
    fn enters_exactly_at_threshold() {
        let i = EntryInputs {
            score: 55,
            ..inputs()
        };
        assert_eq!(decide_entry(&i, &params()), EntryDecision::Enter);
    }

    #[test]
    fn skips_when_launch_too_old() {
        let i = EntryInputs {
            age_secs: 601,
            ..inputs()
        };
        assert_eq!(
            decide_entry(&i, &params()),
            EntryDecision::Skip("stale: launch too old")
        );
    }

    #[test]
    fn skips_when_price_ran_too_far() {
        let i = EntryInputs {
            entry_multiple: Some(10.1),
            ..inputs()
        };
        assert_eq!(
            decide_entry(&i, &params()),
            EntryDecision::Skip("stale: price ran too far from launch")
        );
    }

    #[test]
    fn enters_at_exactly_the_multiple_cap() {
        // <=10x is fine; the cap rejects only strictly beyond it.
        let i = EntryInputs {
            entry_multiple: Some(10.0),
            ..inputs()
        };
        assert_eq!(decide_entry(&i, &params()), EntryDecision::Enter);
    }

    #[test]
    fn enters_with_no_baseline_when_score_and_age_ok() {
        // A missing baseline must not veto a strong, fresh score (decision: the
        // multiple guard is skipped, not treated as a failure).
        let i = EntryInputs {
            entry_multiple: None,
            ..inputs()
        };
        assert_eq!(decide_entry(&i, &params()), EntryDecision::Enter);
    }

    #[test]
    fn skips_when_buyer_velocity_is_a_frenzy() {
        let i = EntryInputs {
            buyers_per_min: 120.1,
            ..inputs()
        };
        assert_eq!(
            decide_entry(&i, &params()),
            EntryDecision::Skip("frenzy: buyer velocity above cap (honeypot risk)")
        );
    }

    #[test]
    fn enters_at_exactly_the_frenzy_cap() {
        // <= cap is fine; only strictly over is vetoed.
        let i = EntryInputs {
            buyers_per_min: 120.0,
            ..inputs()
        };
        assert_eq!(decide_entry(&i, &params()), EntryDecision::Enter);
    }

    #[test]
    fn frenzy_cap_of_zero_disables_the_guard() {
        let p = EntryParams {
            max_buyers_per_min: 0.0,
            ..params()
        };
        let i = EntryInputs {
            buyers_per_min: 10_000.0,
            ..inputs()
        };
        assert_eq!(decide_entry(&i, &p), EntryDecision::Enter);
    }

    // ---- Entry-MC floor (docs/EDGE-ANALYSIS.md §13) ------------------------

    fn mc_params() -> EntryParams {
        EntryParams {
            min_mc_weth: 2.7,
            ..params()
        }
    }

    #[test]
    fn mc_floor_disabled_by_default() {
        // `params()` ships with `min_mc_weth: 0.0` — a thin token still enters.
        let i = EntryInputs {
            mc_weth: Some(0.01),
            ..inputs()
        };
        assert_eq!(decide_entry(&i, &params()), EntryDecision::Enter);
    }

    #[test]
    fn skips_when_mc_below_floor() {
        let i = EntryInputs {
            mc_weth: Some(2.69),
            ..inputs()
        };
        assert_eq!(
            decide_entry(&i, &mc_params()),
            EntryDecision::Skip("thin: market cap below floor (rug-density risk)")
        );
    }

    #[test]
    fn enters_at_exactly_the_mc_floor() {
        // >= floor is fine; only strictly below is vetoed (mirrors every other
        // boundary convention in this module).
        let i = EntryInputs {
            mc_weth: Some(2.7),
            ..inputs()
        };
        assert_eq!(decide_entry(&i, &mc_params()), EntryDecision::Enter);
    }

    #[test]
    fn missing_mc_data_does_not_veto() {
        // "we don't know the MC yet" is not itself a reason to reject an
        // otherwise-qualifying score — same convention as the missing-baseline
        // `entry_multiple` case.
        let i = EntryInputs {
            mc_weth: None,
            ..inputs()
        };
        assert_eq!(decide_entry(&i, &mc_params()), EntryDecision::Enter);
    }

    #[test]
    fn score_is_checked_before_staleness() {
        // A low score on an also-stale launch reports the score reason (the
        // primary signal), not staleness — deterministic precedence.
        let i = EntryInputs {
            score: 10,
            age_secs: 999,
            entry_multiple: Some(50.0),
            buyers_per_min: 40.0,
            mc_weth: Some(5.0),
        };
        assert_eq!(
            decide_entry(&i, &params()),
            EntryDecision::Skip("score below threshold")
        );
    }

    // ---- Runtime-editable exposure limits (A7, 2026-07-26 plan) -----------

    /// Same minimal `envy::from_iter` shape as `config::tests::required_env`
    /// (not exported from that private test module, so duplicated here) —
    /// the 6 fields `Config` has no `#[serde(default)]` for.
    fn min_cfg() -> Config {
        let vars = [
            ("DATABASE_URL", "postgres://x"),
            ("ALCHEMY_WS", ""),
            ("ALCHEMY_RPC", ""),
            ("SEQUENCER_FEED_WS", ""),
            ("PUBLIC_RPC", ""),
            ("SERVER_BIND", "127.0.0.1:8080"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()));
        envy::from_iter(vars).expect("envy should deserialize with only the required fields set")
    }

    #[test]
    fn from_control_falls_back_to_config_when_no_override_is_set() {
        let cfg = min_cfg();
        let control = crate::control::ControlState::new(crate::control::ExecMode::Paper, false);
        let from_control = ExposureLimits::from_control(&control, &cfg);
        let from_cfg = ExposureLimits::from_cfg(&cfg);
        assert_eq!(from_control.max_concurrent, from_cfg.max_concurrent);
        assert_eq!(
            from_control.max_total_at_risk_weth,
            from_cfg.max_total_at_risk_weth
        );
        assert_eq!(from_control.per_token_max_weth, from_cfg.per_token_max_weth);
        assert_eq!(
            from_control.daily_loss_breaker_weth,
            from_cfg.daily_loss_breaker_weth
        );
    }

    #[test]
    fn from_control_uses_the_override_only_for_fields_that_are_set() {
        let cfg = min_cfg();
        let control = crate::control::ControlState::new_with_risk_limits(
            crate::control::ExecMode::Paper,
            false,
            crate::types::RiskLimitsOverride {
                max_concurrent_positions: Some(9),
                max_total_at_risk_weth: None,
                per_token_max_weth: Some(0.5),
                daily_loss_breaker_weth: None,
            },
        );
        let effective = ExposureLimits::from_control(&control, &cfg);
        let defaults = ExposureLimits::from_cfg(&cfg);
        assert_eq!(effective.max_concurrent, 9);
        assert_eq!(effective.per_token_max_weth, 0.5);
        // Untouched fields still come from `Config`.
        assert_eq!(
            effective.max_total_at_risk_weth,
            defaults.max_total_at_risk_weth
        );
        assert_eq!(
            effective.daily_loss_breaker_weth,
            defaults.daily_loss_breaker_weth
        );
    }

    fn limits() -> ExposureLimits {
        ExposureLimits {
            max_concurrent: 4,
            max_total_at_risk_weth: 0.5,
            per_token_max_weth: 0.1,
            daily_loss_breaker_weth: 0.2,
        }
    }

    fn exposure() -> ExposureSnapshot {
        ExposureSnapshot {
            open_count: 1,
            total_at_risk_weth: 0.1,
            token_at_risk_weth: 0.0,
            realized_pnl_window_weth: 0.0,
        }
    }

    #[test]
    fn allows_a_new_entry_within_all_limits() {
        assert_eq!(
            check_exposure(0.02, &exposure(), &limits()),
            EntryDecision::Enter
        );
    }

    #[test]
    fn blocks_at_max_concurrent() {
        let s = ExposureSnapshot {
            open_count: 4,
            ..exposure()
        };
        assert_eq!(
            check_exposure(0.02, &s, &limits()),
            EntryDecision::Skip("exposure: at max concurrent positions")
        );
    }

    #[test]
    fn blocks_when_daily_loss_breaker_tripped() {
        // Exactly at the breaker magnitude trips it.
        let s = ExposureSnapshot {
            realized_pnl_window_weth: -0.2,
            ..exposure()
        };
        assert_eq!(
            check_exposure(0.02, &s, &limits()),
            EntryDecision::Skip("exposure: daily loss breaker tripped")
        );
    }

    #[test]
    fn a_realized_profit_never_trips_the_breaker() {
        let s = ExposureSnapshot {
            realized_pnl_window_weth: 0.5,
            ..exposure()
        };
        assert_eq!(check_exposure(0.02, &s, &limits()), EntryDecision::Enter);
    }

    #[test]
    fn blocks_when_new_entry_would_exceed_total_at_risk() {
        let s = ExposureSnapshot {
            open_count: 3,
            total_at_risk_weth: 0.49,
            ..exposure()
        };
        assert_eq!(
            check_exposure(0.02, &s, &limits()),
            EntryDecision::Skip("exposure: over max total at risk")
        );
    }

    #[test]
    fn blocks_when_new_entry_would_exceed_per_token_cap() {
        let s = ExposureSnapshot {
            token_at_risk_weth: 0.09,
            ..exposure()
        };
        assert_eq!(
            check_exposure(0.02, &s, &limits()),
            EntryDecision::Skip("exposure: over per-token cap")
        );
    }

    #[test]
    fn allows_an_entry_landing_exactly_on_the_total_cap() {
        // total + new == cap is allowed; only strictly over is blocked.
        let s = ExposureSnapshot {
            total_at_risk_weth: 0.48,
            ..exposure()
        };
        assert_eq!(check_exposure(0.02, &s, &limits()), EntryDecision::Enter);
    }

    // ---- Scale-in exposure gate (2026-07-27) -------------------------------

    #[test]
    fn scale_in_ignores_the_per_token_cap_that_blocks_a_new_entry() {
        // The exact production shape: a leader clip roughly the size of the
        // per-token cap, on a token we already hold one clip of. A new entry
        // is refused; the add is admitted.
        let s = ExposureSnapshot {
            token_at_risk_weth: 0.09,
            ..exposure()
        };
        assert_eq!(
            check_exposure(0.02, &s, &limits()),
            EntryDecision::Skip("exposure: over per-token cap")
        );
        assert_eq!(
            check_scale_in_exposure(0.02, &s, &limits()),
            EntryDecision::Enter
        );
    }

    #[test]
    fn scale_in_ignores_the_concurrency_cap() {
        // An add opens no new position, so being at max concurrent is not a
        // reason to refuse it.
        let s = ExposureSnapshot {
            open_count: 4,
            ..exposure()
        };
        assert_eq!(
            check_scale_in_exposure(0.02, &s, &limits()),
            EntryDecision::Enter
        );
    }

    #[test]
    fn scale_in_still_respects_total_at_risk() {
        let s = ExposureSnapshot {
            total_at_risk_weth: 0.49,
            token_at_risk_weth: 0.09,
            ..exposure()
        };
        assert_eq!(
            check_scale_in_exposure(0.02, &s, &limits()),
            EntryDecision::Skip("exposure: over max total at risk")
        );
    }

    #[test]
    fn scale_in_still_respects_the_daily_loss_breaker() {
        let s = ExposureSnapshot {
            realized_pnl_window_weth: -0.2,
            ..exposure()
        };
        assert_eq!(
            check_scale_in_exposure(0.02, &s, &limits()),
            EntryDecision::Skip("exposure: daily loss breaker tripped")
        );
    }

    // ---- Confirmation add (Task 4.2) ---------------------------------------

    fn confirm_params() -> ConfirmParams {
        ConfirmParams {
            min_score: 55,
            window_start_secs: 120,
            window_end_secs: 300,
        }
    }

    fn confirm_inputs() -> ConfirmInputs {
        ConfirmInputs {
            score: 60,
            age_secs: 150,
            buyers_per_min_now: 20.0,
            buyers_per_min_at_entry: 12.0,
            top10_pct_now: Some(15.0),
            top10_pct_at_entry: Some(22.0),
        }
    }

    #[test]
    fn confirms_add_when_all_signals_improve_inside_the_window() {
        assert_eq!(
            decide_confirm_add(&confirm_inputs(), &confirm_params()),
            EntryDecision::Enter
        );
    }

    #[test]
    fn skips_before_the_window_opens() {
        let i = ConfirmInputs {
            age_secs: 119,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&i, &confirm_params()),
            EntryDecision::Skip("outside confirmation window")
        );
    }

    #[test]
    fn skips_after_the_window_closes() {
        let i = ConfirmInputs {
            age_secs: 301,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&i, &confirm_params()),
            EntryDecision::Skip("outside confirmation window")
        );
    }

    #[test]
    fn allows_add_exactly_at_the_window_bounds() {
        let start = ConfirmInputs {
            age_secs: 120,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&start, &confirm_params()),
            EntryDecision::Enter
        );
        let end = ConfirmInputs {
            age_secs: 300,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&end, &confirm_params()),
            EntryDecision::Enter
        );
    }

    #[test]
    fn skips_when_score_has_fallen_below_threshold() {
        let i = ConfirmInputs {
            score: 54,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&i, &confirm_params()),
            EntryDecision::Skip("score below threshold")
        );
    }

    #[test]
    fn skips_when_buyer_velocity_has_not_accelerated() {
        let i = ConfirmInputs {
            buyers_per_min_now: 12.0,
            buyers_per_min_at_entry: 12.0,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&i, &confirm_params()),
            EntryDecision::Skip("buyer acceleration not positive")
        );
    }

    #[test]
    fn skips_when_concentration_has_risen() {
        let i = ConfirmInputs {
            top10_pct_now: Some(25.0),
            top10_pct_at_entry: Some(22.0),
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&i, &confirm_params()),
            EntryDecision::Skip("concentration not falling")
        );
    }

    #[test]
    fn skips_when_concentration_is_flat() {
        // Equal counts as "not falling", not a pass.
        let i = ConfirmInputs {
            top10_pct_now: Some(22.0),
            top10_pct_at_entry: Some(22.0),
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&i, &confirm_params()),
            EntryDecision::Skip("concentration not falling")
        );
    }

    #[test]
    fn missing_concentration_data_does_not_veto() {
        // Unmeasurable at either checkpoint: don't block on missing data.
        let now_missing = ConfirmInputs {
            top10_pct_now: None,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&now_missing, &confirm_params()),
            EntryDecision::Enter
        );
        let entry_missing = ConfirmInputs {
            top10_pct_at_entry: None,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&entry_missing, &confirm_params()),
            EntryDecision::Enter
        );
    }

    #[test]
    fn window_is_checked_before_other_signals() {
        // Outside the window AND a bad score: reports the window reason first.
        let i = ConfirmInputs {
            age_secs: 10,
            score: 1,
            ..confirm_inputs()
        };
        assert_eq!(
            decide_confirm_add(&i, &confirm_params()),
            EntryDecision::Skip("outside confirmation window")
        );
    }
}
