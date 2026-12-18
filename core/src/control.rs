//! Master switch (mode ladder) + kill switch — the gate every send-path checks
//! before it can act (Milestone 0, exits-first execution plan).
//!
//! Three pieces of state, held in an `Arc<ControlState>` shared across the
//! server and (from M1) the position/entry engines:
//!
//! * **mode** — the `paper → confirm → auto` ladder (spec §6). `paper` simulates
//!   fills, `confirm` proposes and waits for a human tap, `auto` sends directly.
//! * **killed** — a hard override. When set, all *entries* halt immediately;
//!   open positions are still managed to exit by default (spec §9). It outranks
//!   `mode` entirely.
//! * **copy_allow_v4** — admin-dashboard toggle for the V4 live path
//!   (2026-07-26 plan Phase 2, migration `0023`). Deliberately lives here
//!   rather than as a `Config`/env-var-only flag: `RadarSwapperV4` is
//!   already deployed on-chain (see `bin/deploy_swapper_v4`), so flipping
//!   this is meant to be a live `/control/copy-allow-v4` toggle, not a
//!   redeploy — the "go live is an admin dashboard switch" requirement this
//!   plan phase exists to satisfy.
//! * **copy_allow_v2** — same shape for Uniswap V2 live execution
//!   (2026-07-30 V2 Live Executor, migration `0037` / `/control/copy-allow-v2`).
//!   Default off until `RadarSwapperV2` is deployed and funded.
//! * **float_rebalance_enabled** — admin-dashboard toggle for
//!   `execution::rebalance` (2026-07-30 float autorebalancing, migration
//!   `0038` / `/control/float-rebalance`). Same reasoning as `copy_allow_*`:
//!   the periodic task and the `FLOAT_MIN_*`/`FLOAT_TARGET_*` sizing already
//!   exist at boot, so going live is meant to be a dashboard flip, not a
//!   redeploy. Default off — float stays operator-managed via manual
//!   `/wallet/transfer` until explicitly enabled.
//! * **copy_solo_enabled** / **copy_cluster_enabled** / **copy_fast_path** —
//!   independent execution-mode toggles (2026-07-31 cluster + fast-copy,
//!   migration `0040` / `/control/copy-solo` / `/control/copy-cluster` /
//!   `/control/copy-fast-path`). Solo defaults on (existing flow stays live);
//!   cluster and fast-path default off until explicitly enabled.
//!
//! The in-memory copy is atomics (lock-free hot-path reads). Every mutation
//! writes the persistent `control` row FIRST, then updates the atomic, so a
//! crash between the two can only ever *lose* the in-memory change, never the
//! durable one — and boot reloads from the DB. A kill can never be silently
//! dropped.

use crate::store::Store;
use crate::types::{ClusterParams, RiskLimitsOverride};
use anyhow::{bail, Result};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};

/// Validate dashboard-editable cluster knobs against the Global Constraints
/// (scout/confirm `> 0` and `≤ 1`; window `5…120`; neo min `≥ 0` and `≤ 1`;
/// TP mult `> 1`; TP pct `1…100`; max hold `> 0`).
pub fn validate_cluster_params(p: &ClusterParams) -> Result<(), String> {
    if !(p.scout_weth > 0.0 && p.scout_weth <= 1.0) {
        return Err("scout_weth must be > 0 and <= 1".into());
    }
    if !(p.confirm_weth > 0.0 && p.confirm_weth <= 1.0) {
        return Err("confirm_weth must be > 0 and <= 1".into());
    }
    if !(5..=120).contains(&p.window_secs) {
        return Err("window_secs must be between 5 and 120".into());
    }
    if !(p.neo_min_buy_weth >= 0.0 && p.neo_min_buy_weth <= 1.0) {
        return Err("neo_min_buy_weth must be >= 0 and <= 1".into());
    }
    if p.tp_mult <= 1.0 {
        return Err("tp_mult must be > 1".into());
    }
    if !(1..=100).contains(&p.tp_pct) {
        return Err("tp_pct must be between 1 and 100".into());
    }
    if p.max_hold_secs <= 0 {
        return Err("max_hold_secs must be > 0".into());
    }
    Ok(())
}

/// The execution mode ladder. `repr(u8)` so it can live in an `AtomicU8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExecMode {
    Paper = 0,
    Confirm = 1,
    Auto = 2,
}

impl ExecMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ExecMode::Paper => "paper",
            ExecMode::Confirm => "confirm",
            ExecMode::Auto => "auto",
        }
    }

    /// Parse a mode string (case-insensitive). Unknown values are a hard error
    /// rather than silently defaulting — a typo in `EXEC_MODE` or a bad REST
    /// body should surface, not quietly leave the system in `paper`.
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "paper" => Ok(ExecMode::Paper),
            "confirm" => Ok(ExecMode::Confirm),
            "auto" => Ok(ExecMode::Auto),
            other => bail!("invalid exec mode '{other}' (want paper|confirm|auto)"),
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => ExecMode::Confirm,
            2 => ExecMode::Auto,
            _ => ExecMode::Paper,
        }
    }
}

/// Shared control state. Cheap to clone the `Arc`; reads are lock-free atomics.
pub struct ControlState {
    mode: AtomicU8,
    killed: AtomicBool,
    copy_allow_v4: AtomicBool,
    copy_allow_v2: AtomicBool,
    float_rebalance_enabled: AtomicBool,
    copy_solo_enabled: AtomicBool,
    copy_cluster_enabled: AtomicBool,
    copy_fast_path: AtomicBool,
    /// A7 (2026-07-26 copytrade-paper-to-live plan): exposure-cap overrides.
    /// Not an atomic — read once per entry attempt, not a hot-loop value —
    /// so a plain `RwLock` (readers never block each other) beats bit-packing
    /// four `Option<f64>`/`Option<u32>` fields into atomics for no real gain.
    risk_limits: RwLock<RiskLimitsOverride>,
    /// Cluster strategy knobs (migration `0043` / `/control/cluster-params`).
    /// Same `RwLock` shape as `risk_limits`: hot path is one read before
    /// each signal decision — never Store/HTTP/RPC.
    cluster_params: RwLock<ClusterParams>,
}

impl ControlState {
    /// Load persisted control state from the DB (creating the row if needed),
    /// falling back to `cfg_default_mode`/`cfg_default_copy_allow_v4` only on
    /// very first boot (mode) or an unparseable stored value (mode only —
    /// `copy_allow_v4` is a plain bool column, nothing to fail to parse).
    /// Returns an `Arc` ready to share.
    pub async fn load(store: &Store, cfg_default_mode: &str) -> Result<Arc<Self>> {
        // Seed the persisted default from config on very first boot: if the row
        // was just created (still the table default 'paper') but the operator
        // configured a different EXEC_MODE, honour the config once.
        let (
            stored_mode,
            killed,
            copy_allow_v4,
            copy_allow_v2,
            float_rebalance_enabled,
            copy_solo_enabled,
            copy_cluster_enabled,
            copy_fast_path,
            risk_limits,
            cluster_params,
        ) = store.load_control().await?;
        let mode = match ExecMode::parse(&stored_mode) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(?e, stored = %stored_mode, "unparseable stored control mode; using config default");
                ExecMode::parse(cfg_default_mode).unwrap_or(ExecMode::Paper)
            }
        };
        // `copy_allow_v4` / `copy_allow_v2` / `float_rebalance_enabled` /
        // `copy_solo_enabled` / `copy_cluster_enabled` / `copy_fast_path`
        // have no config-seeding step (unlike `mode`): the migration column
        // defaults already match, and these switches are meant to be
        // dashboard-toggled — the DB row is the single source of truth
        // from the very first boot.
        Ok(Arc::new(Self {
            mode: AtomicU8::new(mode as u8),
            killed: AtomicBool::new(killed),
            copy_allow_v4: AtomicBool::new(copy_allow_v4),
            copy_allow_v2: AtomicBool::new(copy_allow_v2),
            float_rebalance_enabled: AtomicBool::new(float_rebalance_enabled),
            copy_solo_enabled: AtomicBool::new(copy_solo_enabled),
            copy_cluster_enabled: AtomicBool::new(copy_cluster_enabled),
            copy_fast_path: AtomicBool::new(copy_fast_path),
            risk_limits: RwLock::new(risk_limits),
            cluster_params: RwLock::new(cluster_params),
        }))
    }

    /// In-memory constructor (tests / non-persistent contexts).
    pub fn new(mode: ExecMode, killed: bool) -> Arc<Self> {
        Arc::new(Self {
            mode: AtomicU8::new(mode as u8),
            killed: AtomicBool::new(killed),
            copy_allow_v4: AtomicBool::new(false),
            copy_allow_v2: AtomicBool::new(false),
            float_rebalance_enabled: AtomicBool::new(false),
            // Solo defaults on (existing flow stays live); cluster + fast-path
            // default off — matches migration `0040` column defaults.
            copy_solo_enabled: AtomicBool::new(true),
            copy_cluster_enabled: AtomicBool::new(false),
            copy_fast_path: AtomicBool::new(false),
            risk_limits: RwLock::new(RiskLimitsOverride::default()),
            cluster_params: RwLock::new(ClusterParams::default()),
        })
    }

    /// Same as [`Self::new`] but seeded with a risk-limit override — for
    /// `ExposureLimits::from_control` tests that need one without a `Store`
    /// to persist through.
    #[cfg(test)]
    pub fn new_with_risk_limits(
        mode: ExecMode,
        killed: bool,
        risk_limits: RiskLimitsOverride,
    ) -> Arc<Self> {
        Arc::new(Self {
            mode: AtomicU8::new(mode as u8),
            killed: AtomicBool::new(killed),
            copy_allow_v4: AtomicBool::new(false),
            copy_allow_v2: AtomicBool::new(false),
            float_rebalance_enabled: AtomicBool::new(false),
            copy_solo_enabled: AtomicBool::new(true),
            copy_cluster_enabled: AtomicBool::new(false),
            copy_fast_path: AtomicBool::new(false),
            risk_limits: RwLock::new(risk_limits),
            cluster_params: RwLock::new(ClusterParams::default()),
        })
    }

    /// In-memory flip of `copy_allow_v4` without a `Store` — for unit tests
    /// that co-assert new-entry halt vs open-manager reachability.
    #[cfg(test)]
    pub fn set_copy_allow_v4_for_test(&self, enabled: bool) {
        self.copy_allow_v4.store(enabled, Ordering::SeqCst);
    }

    /// In-memory flip of `copy_allow_v2` without a `Store` — for unit tests.
    #[cfg(test)]
    pub fn set_copy_allow_v2_for_test(&self, enabled: bool) {
        self.copy_allow_v2.store(enabled, Ordering::SeqCst);
    }

    /// In-memory flip of `float_rebalance_enabled` without a `Store` — for
    /// unit tests.
    #[cfg(test)]
    pub fn set_float_rebalance_enabled_for_test(&self, enabled: bool) {
        self.float_rebalance_enabled.store(enabled, Ordering::SeqCst);
    }

    /// In-memory flip of `copy_solo_enabled` without a `Store` — for unit tests.
    #[cfg(test)]
    pub fn set_copy_solo_enabled_for_test(&self, enabled: bool) {
        self.copy_solo_enabled.store(enabled, Ordering::SeqCst);
    }

    /// In-memory flip of `copy_cluster_enabled` without a `Store` — for unit tests.
    #[cfg(test)]
    pub fn set_copy_cluster_enabled_for_test(&self, enabled: bool) {
        self.copy_cluster_enabled.store(enabled, Ordering::SeqCst);
    }

    /// In-memory flip of `copy_fast_path` without a `Store` — for unit tests.
    #[cfg(test)]
    pub fn set_copy_fast_path_for_test(&self, enabled: bool) {
        self.copy_fast_path.store(enabled, Ordering::SeqCst);
    }

    pub fn mode(&self) -> ExecMode {
        ExecMode::from_u8(self.mode.load(Ordering::SeqCst))
    }

    pub fn is_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    /// Admin-dashboard toggle for the V4 live path (see module doc).
    pub fn copy_allow_v4(&self) -> bool {
        self.copy_allow_v4.load(Ordering::SeqCst)
    }

    /// Admin-dashboard toggle for the V2 live path (see module doc).
    pub fn copy_allow_v2(&self) -> bool {
        self.copy_allow_v2.load(Ordering::SeqCst)
    }

    /// Admin-dashboard toggle for `execution::rebalance` (see module doc).
    pub fn float_rebalance_enabled(&self) -> bool {
        self.float_rebalance_enabled.load(Ordering::SeqCst)
    }

    /// Admin-dashboard toggle for solo-copy live entries (see module doc).
    pub fn copy_solo_enabled(&self) -> bool {
        self.copy_solo_enabled.load(Ordering::SeqCst)
    }

    /// Admin-dashboard toggle for cluster-mode entries (see module doc).
    pub fn copy_cluster_enabled(&self) -> bool {
        self.copy_cluster_enabled.load(Ordering::SeqCst)
    }

    /// Admin-dashboard toggle for feed fast-path decode/broadcast (see module doc).
    pub fn copy_fast_path(&self) -> bool {
        self.copy_fast_path.load(Ordering::SeqCst)
    }

    /// True only when the system is allowed to open NEW positions: not killed,
    /// and in a mode that acts (`confirm`/`auto` propose or send; `paper` is a
    /// simulation but still "allowed to enter" a paper position). The caller
    /// decides simulate-vs-send from `mode()`; this is just the kill gate.
    pub fn entries_allowed(&self) -> bool {
        !self.is_killed()
    }

    /// Set the mode: DB first (durable), then the atomic.
    pub async fn set_mode(&self, store: &Store, mode: ExecMode) -> Result<()> {
        store.set_control_mode(mode.as_str()).await?;
        self.mode.store(mode as u8, Ordering::SeqCst);
        tracing::warn!(mode = mode.as_str(), "execution mode changed");
        Ok(())
    }

    /// Set the kill flag: DB first (durable), then the atomic.
    pub async fn set_killed(&self, store: &Store, killed: bool) -> Result<()> {
        store.set_control_killed(killed).await?;
        self.killed.store(killed, Ordering::SeqCst);
        tracing::warn!(killed, "kill switch toggled");
        Ok(())
    }

    /// Set the V4 live toggle: DB first (durable), then the atomic.
    pub async fn set_copy_allow_v4(&self, store: &Store, enabled: bool) -> Result<()> {
        store.set_control_copy_allow_v4(enabled).await?;
        self.copy_allow_v4.store(enabled, Ordering::SeqCst);
        tracing::warn!(enabled, "V4 copy-allow toggled");
        Ok(())
    }

    /// Set the V2 live toggle: DB first (durable), then the atomic.
    pub async fn set_copy_allow_v2(&self, store: &Store, enabled: bool) -> Result<()> {
        store.set_control_copy_allow_v2(enabled).await?;
        self.copy_allow_v2.store(enabled, Ordering::SeqCst);
        tracing::warn!(enabled, "V2 copy-allow toggled");
        Ok(())
    }

    /// Set the autorebalancer toggle: DB first (durable), then the atomic.
    pub async fn set_float_rebalance_enabled(&self, store: &Store, enabled: bool) -> Result<()> {
        store.set_control_float_rebalance_enabled(enabled).await?;
        self.float_rebalance_enabled.store(enabled, Ordering::SeqCst);
        tracing::warn!(enabled, "float autorebalance toggled");
        Ok(())
    }

    /// Set the solo-copy toggle: DB first (durable), then the atomic.
    pub async fn set_copy_solo_enabled(&self, store: &Store, enabled: bool) -> Result<()> {
        store.set_control_copy_solo_enabled(enabled).await?;
        self.copy_solo_enabled.store(enabled, Ordering::SeqCst);
        tracing::warn!(enabled, "solo copy toggled");
        Ok(())
    }

    /// Set the cluster-mode toggle: DB first (durable), then the atomic.
    pub async fn set_copy_cluster_enabled(&self, store: &Store, enabled: bool) -> Result<()> {
        store.set_control_copy_cluster_enabled(enabled).await?;
        self.copy_cluster_enabled.store(enabled, Ordering::SeqCst);
        tracing::warn!(enabled, "cluster copy toggled");
        Ok(())
    }

    /// Set the feed fast-path toggle: DB first (durable), then the atomic.
    pub async fn set_copy_fast_path(&self, store: &Store, enabled: bool) -> Result<()> {
        store.set_control_copy_fast_path(enabled).await?;
        self.copy_fast_path.store(enabled, Ordering::SeqCst);
        tracing::warn!(enabled, "copy fast-path toggled");
        Ok(())
    }

    /// A7's current per-field exposure-cap override — `None` fields fall
    /// back to `Config` (see `execution::entry::ExposureLimits::from_control`).
    pub fn risk_limits(&self) -> RiskLimitsOverride {
        // Lock is never held across an `.await` and the critical section is a
        // plain struct copy — a poisoned lock here would mean an earlier
        // panic while holding it elsewhere in this file, which never happens
        // (writes are pure `RwLock::write` field assignment). `unwrap` matches
        // this file's failure posture: prefer a clear panic to silently
        // returning stale/default limits.
        *self.risk_limits.read().unwrap()
    }

    /// Set the risk-limit overrides: DB first (durable), then the in-memory
    /// copy — same ordering as every other `set_*` here. Takes the whole
    /// struct rather than per-field params so the caller (the `/control/risk-limits`
    /// handler) decides once, from the request body, which fields are being
    /// changed vs. reset to default (`None`), and this just persists exactly
    /// that.
    pub async fn set_risk_limits(&self, store: &Store, limits: RiskLimitsOverride) -> Result<()> {
        store.set_control_risk_limits(&limits).await?;
        *self.risk_limits.write().unwrap() = limits;
        tracing::warn!(?limits, "risk limits changed");
        Ok(())
    }

    /// Current cluster strategy knobs (scout/confirm sizes, window, NEO min).
    pub fn cluster_params(&self) -> ClusterParams {
        *self.cluster_params.read().unwrap()
    }

    /// Set cluster params: DB first (durable), then the in-memory copy —
    /// same ordering as every other `set_*` here.
    pub async fn set_cluster_params(&self, store: &Store, params: ClusterParams) -> Result<()> {
        store.set_control_cluster_params(&params).await?;
        *self.cluster_params.write().unwrap() = params;
        tracing::warn!(?params, "cluster params changed");
        Ok(())
    }

    /// In-memory flip of cluster params without a `Store` — for unit tests.
    #[cfg(test)]
    pub fn set_cluster_params_for_test(&self, params: ClusterParams) {
        *self.cluster_params.write().unwrap() = params;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_round_trips_through_string() {
        for m in [ExecMode::Paper, ExecMode::Confirm, ExecMode::Auto] {
            assert_eq!(ExecMode::parse(m.as_str()).unwrap(), m);
        }
    }

    #[test]
    fn mode_parse_is_case_insensitive_and_trims() {
        assert_eq!(ExecMode::parse("  AUTO ").unwrap(), ExecMode::Auto);
        assert_eq!(ExecMode::parse("Confirm").unwrap(), ExecMode::Confirm);
    }

    #[test]
    fn unknown_mode_is_an_error() {
        assert!(ExecMode::parse("yolo").is_err());
    }

    #[test]
    fn kill_gate_blocks_entries() {
        let c = ControlState::new(ExecMode::Auto, false);
        assert!(c.entries_allowed());
        c.killed.store(true, Ordering::SeqCst);
        assert!(!c.entries_allowed());
    }

    #[test]
    fn copy_mode_toggles_default_match_migration() {
        let c = ControlState::new(ExecMode::Paper, false);
        assert!(c.copy_solo_enabled(), "solo defaults on");
        assert!(!c.copy_cluster_enabled(), "cluster defaults off");
        assert!(!c.copy_fast_path(), "fast-path defaults off");
    }

    #[test]
    fn copy_mode_toggles_flip_in_memory() {
        let c = ControlState::new(ExecMode::Paper, false);
        c.set_copy_solo_enabled_for_test(false);
        c.set_copy_cluster_enabled_for_test(true);
        c.set_copy_fast_path_for_test(true);
        assert!(!c.copy_solo_enabled());
        assert!(c.copy_cluster_enabled());
        assert!(c.copy_fast_path());
    }

    #[test]
    fn cluster_params_default_match_migration() {
        let c = ControlState::new(ExecMode::Paper, false);
        let p = c.cluster_params();
        assert_eq!(p.scout_weth, 0.03);
        assert_eq!(p.confirm_weth, 0.07);
        assert_eq!(p.window_secs, 30);
        assert_eq!(p.neo_min_buy_weth, 0.05);
        assert_eq!(p.tp_mult, 3.0);
        assert_eq!(p.tp_pct, 30);
        assert_eq!(p.max_hold_secs, 28_800);
    }

    #[test]
    fn cluster_params_set_for_test_flips_in_memory() {
        let c = ControlState::new(ExecMode::Paper, false);
        c.set_cluster_params_for_test(ClusterParams {
            scout_weth: 0.05,
            confirm_weth: 0.1,
            window_secs: 15,
            neo_min_buy_weth: 0.02,
            tp_mult: 4.0,
            tp_pct: 25,
            max_hold_secs: 14_400,
        });
        let p = c.cluster_params();
        assert_eq!(p.scout_weth, 0.05);
        assert_eq!(p.window_secs, 15);
        assert_eq!(p.tp_mult, 4.0);
        assert_eq!(p.tp_pct, 25);
        assert_eq!(p.max_hold_secs, 14_400);
    }

    #[test]
    fn validate_cluster_params_rejects_bad_ranges() {
        assert!(validate_cluster_params(&ClusterParams {
            scout_weth: 0.0,
            ..Default::default()
        })
        .is_err());
        assert!(validate_cluster_params(&ClusterParams {
            scout_weth: 1.1,
            ..Default::default()
        })
        .is_err());
        assert!(validate_cluster_params(&ClusterParams {
            window_secs: 4,
            ..Default::default()
        })
        .is_err());
        assert!(validate_cluster_params(&ClusterParams {
            window_secs: 121,
            ..Default::default()
        })
        .is_err());
        assert!(validate_cluster_params(&ClusterParams {
            neo_min_buy_weth: -0.1,
            ..Default::default()
        })
        .is_err());
        assert!(validate_cluster_params(&ClusterParams {
            tp_mult: 1.0,
            ..Default::default()
        })
        .is_err());
        assert!(validate_cluster_params(&ClusterParams {
            tp_pct: 0,
            ..Default::default()
        })
        .is_err());
        assert!(validate_cluster_params(&ClusterParams {
            max_hold_secs: 0,
            ..Default::default()
        })
        .is_err());
        assert!(validate_cluster_params(&ClusterParams::default()).is_ok());
    }
}
