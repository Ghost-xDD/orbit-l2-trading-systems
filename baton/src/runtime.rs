use std::sync::Arc;

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use solana_sdk::pubkey::Pubkey;

use crate::detect::{Lane, DEFAULT_CAP_SOL, DEFAULT_SIZE_SOL};
use crate::types::{exit_profile_for_mode, ExitMode, ExitProfile};

pub const DEFAULT_ROUTINE_TIP_SOL: f64 = 0.0001;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaneBuySol {
    pub leftover: f64,
    pub pack_a: f64,
    pub pack_b: f64,
}

impl LaneBuySol {
    pub fn all(v: f64) -> Self {
        Self {
            leftover: v,
            pack_a: v,
            pack_b: v,
        }
    }

    pub fn for_lane(self, lane: Lane) -> f64 {
        match lane {
            Lane::LeftoverEarly => self.leftover,
            Lane::PackA => self.pack_a,
            Lane::PackB => self.pack_b,
        }
    }
}

#[derive(Clone)]
struct Inner {
    armed: bool,
    dry_run: bool,
    killed: bool,
    buy_sol: f64,
    cap_sol: f64,
    jito_tip_sol: f64,
    jito_tip_routine_sol: f64,
    lane_buy_sol: LaneBuySol,
    exit: ExitProfile,
    pin: Option<Pubkey>,
}

#[derive(Clone)]
pub struct RuntimeState {
    inner: Arc<ArcSwap<Inner>>,
}

pub struct RuntimeSnapshot {
    pub armed: bool,
    pub dry_run: bool,
    pub killed: bool,
    pub buy_sol: f64,
    pub cap_sol: f64,
    pub jito_tip_sol: f64,
    pub jito_tip_routine_sol: f64,
    pub lane_buy_sol: LaneBuySol,
    pub exit: ExitProfile,
    pub pin: Option<Pubkey>,
    pub status_word: &'static str,
}

impl RuntimeSnapshot {
    pub fn size_for_lane(&self, lane: Lane) -> f64 {
        self.lane_buy_sol.for_lane(lane)
    }

    pub fn exposure_would_exceed(&self, committed_sol: f64, size: f64) -> bool {
        let committed = crate::config::lamports(committed_sol);
        let add = crate::config::lamports(size);
        let cap = crate::config::lamports(self.cap_sol);
        committed.saturating_add(add) > cap
    }
}

fn status_word(killed: bool, armed: bool, dry_run: bool) -> &'static str {
    if killed {
        "KILL"
    } else if !armed {
        "DISARMED"
    } else if dry_run {
        "DRY"
    } else {
        "ARMED"
    }
}

impl RuntimeState {
    pub fn boot(buy_sol: f64, tip: f64) -> Self {
        Self {
            inner: Arc::new(ArcSwap::from_pointee(Inner {
                armed: false,
                dry_run: true,
                killed: false,
                buy_sol,
                cap_sol: DEFAULT_CAP_SOL,
                jito_tip_sol: tip,
                jito_tip_routine_sol: DEFAULT_ROUTINE_TIP_SOL,
                lane_buy_sol: LaneBuySol::all(DEFAULT_SIZE_SOL),
                exit: exit_profile_for_mode(ExitMode::Metronome).expect("metronome default"),
                pin: None,
            })),
        }
    }

    pub fn snapshot(&self) -> RuntimeSnapshot {
        let inner = self.inner.load();
        RuntimeSnapshot {
            armed: inner.armed,
            dry_run: inner.dry_run,
            killed: inner.killed,
            buy_sol: inner.buy_sol,
            cap_sol: inner.cap_sol,
            jito_tip_sol: inner.jito_tip_sol,
            jito_tip_routine_sol: inner.jito_tip_routine_sol,
            lane_buy_sol: inner.lane_buy_sol,
            exit: inner.exit.clone(),
            pin: inner.pin,
            status_word: status_word(inner.killed, inner.armed, inner.dry_run),
        }
    }

    fn update<F>(&self, mut f: F)
    where
        F: FnMut(&mut Inner),
    {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            f(&mut next);
            Arc::new(next)
        });
    }

    pub fn set_armed(&self, v: bool) {
        self.update(|inner| inner.armed = v);
    }

    pub fn set_dry_run(&self, v: bool) {
        self.update(|inner| inner.dry_run = v);
    }

    pub fn set_killed(&self, v: bool) {
        self.update(|inner| inner.killed = v);
    }

    pub fn set_buy_sol(&self, v: f64) {
        self.update(|inner| {
            inner.buy_sol = v;
            inner.lane_buy_sol = LaneBuySol::all(v);
        });
    }

    pub fn set_cap_sol(&self, v: f64) {
        self.update(|inner| inner.cap_sol = v);
    }

    pub fn set_tip(&self, v: f64) {
        self.update(|inner| inner.jito_tip_sol = v);
    }

    pub fn set_routine_tip(&self, v: f64) {
        self.update(|inner| inner.jito_tip_routine_sol = v);
    }

    pub fn set_lane_buy_sol(&self, lanes: LaneBuySol) {
        self.update(|inner| {
            inner.lane_buy_sol = lanes;
            inner.buy_sol = lanes.leftover;
        });
    }

    pub fn set_exit(&self, p: ExitProfile) {
        self.update(|inner| inner.exit = p.clone());
    }

    pub fn set_pin(&self, p: Option<Pubkey>) {
        self.update(|inner| inner.pin = p);
    }

    /// Load dashboard/sqlite globals. Missing cap/lane fields use boot defaults.
    /// Sizes above cap (legacy `buy_sol: 0.5` vs 0.15 cap) clamp to `DEFAULT_SIZE_SOL`.
    pub fn apply_globals(&self, g: &crate::store::Globals) {
        fn positive(x: f64) -> Option<f64> {
            if x.is_finite() && x > 0.0 {
                Some(x)
            } else {
                None
            }
        }
        fn lane_size(stored: Option<f64>, buy_sol: f64, cap: f64) -> f64 {
            let raw = stored.and_then(positive).unwrap_or(buy_sol);
            if !raw.is_finite() || raw <= 0.0 || raw > cap {
                DEFAULT_SIZE_SOL
            } else {
                raw
            }
        }
        let cap = g.cap_sol.and_then(positive).unwrap_or(DEFAULT_CAP_SOL);
        let routine = g
            .jito_tip_routine_sol
            .and_then(positive)
            .unwrap_or(DEFAULT_ROUTINE_TIP_SOL);
        let lanes = LaneBuySol {
            leftover: lane_size(g.leftover_sol, g.buy_sol, cap),
            pack_a: lane_size(g.pack_a_sol, g.buy_sol, cap),
            pack_b: lane_size(g.pack_b_sol, g.buy_sol, cap),
        };
        self.set_cap_sol(cap);
        self.set_tip(g.jito_tip_sol);
        self.set_routine_tip(routine);
        self.set_lane_buy_sol(lanes);
        self.set_exit(g.exit.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{exit_profile_for_mode, ExitMode};
    use solana_sdk::pubkey::Pubkey;

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    #[test]
    fn boot_is_disarmed_and_dry_run() {
        let rt = RuntimeState::boot(0.05, 0.001);
        let snap = rt.snapshot();
        assert!(!snap.armed);
        assert!(snap.dry_run);
        assert!(!snap.killed);
        assert_eq!(snap.status_word, "DISARMED");
        assert!((snap.buy_sol - 0.05).abs() < 1e-12);
        assert!((snap.cap_sol - 0.15).abs() < 1e-12);
        assert!((snap.jito_tip_sol - 0.001).abs() < 1e-12);
        assert!((snap.jito_tip_routine_sol - 0.0001).abs() < 1e-12);
        assert!((snap.lane_buy_sol.leftover - 0.05).abs() < 1e-12);
        assert!((snap.lane_buy_sol.pack_a - 0.05).abs() < 1e-12);
        assert!((snap.lane_buy_sol.pack_b - 0.05).abs() < 1e-12);
        assert_eq!(
            snap.exit,
            exit_profile_for_mode(ExitMode::Metronome).unwrap()
        );
        assert!(snap.pin.is_none());
    }

    #[test]
    fn set_routine_tip_round_trips() {
        let rt = RuntimeState::boot(0.05, 0.001);
        rt.set_routine_tip(0.0003);
        assert!((rt.snapshot().jito_tip_routine_sol - 0.0003).abs() < 1e-12);
        assert!((rt.snapshot().jito_tip_sol - 0.001).abs() < 1e-12);
    }

    #[test]
    fn exposure_uses_cap() {
        let rt = RuntimeState::boot(0.05, 0.001);
        let snap = rt.snapshot();
        assert!((snap.cap_sol - 0.15).abs() < 1e-12);
        assert!(snap.exposure_would_exceed(0.12, 0.05));
        assert!(!snap.exposure_would_exceed(0.10, 0.05));
        rt.set_cap_sol(0.10);
        let snap = rt.snapshot();
        assert!(snap.exposure_would_exceed(0.08, 0.05));
        assert!(!snap.exposure_would_exceed(0.05, 0.05));
    }

    #[test]
    fn kill_word_is_kill() {
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_killed(true);
        assert_eq!(rt.snapshot().status_word, "KILL");
        rt.set_armed(true);
        rt.set_dry_run(false);
        assert_eq!(rt.snapshot().status_word, "KILL");
    }

    #[test]
    fn arm_and_not_dry_is_armed() {
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let snap = rt.snapshot();
        assert!(snap.armed);
        assert!(!snap.dry_run);
        assert!(!snap.killed);
        assert_eq!(snap.status_word, "ARMED");
    }

    #[test]
    fn armed_and_dry_is_dry() {
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        assert!(rt.snapshot().dry_run);
        assert_eq!(rt.snapshot().status_word, "DRY");
    }

    #[test]
    fn setters_round_trip_size_tip_pin_exit() {
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_buy_sol(1.0);
        rt.set_tip(0.002);
        rt.set_pin(Some(pk(7)));
        let mut exit = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        exit.max_hold_secs = Some(7200);
        rt.set_exit(exit.clone());
        let snap = rt.snapshot();
        assert!((snap.buy_sol - 1.0).abs() < 1e-12);
        assert!((snap.jito_tip_sol - 0.002).abs() < 1e-12);
        assert_eq!(snap.pin, Some(pk(7)));
        assert_eq!(snap.exit, exit);
        rt.set_pin(None);
        assert!(rt.snapshot().pin.is_none());
    }

    #[test]
    fn legacy_half_sol_globals_clamp_under_cap() {
        let rt = RuntimeState::boot(0.05, 0.001);
        let g = crate::store::Globals {
            buy_sol: 0.5,
            jito_tip_sol: 0.001,
            exit: exit_profile_for_mode(ExitMode::Metronome).unwrap(),
            cap_sol: None,
            jito_tip_routine_sol: None,
            leftover_sol: None,
            pack_a_sol: None,
            pack_b_sol: None,
        };
        rt.apply_globals(&g);
        let snap = rt.snapshot();
        assert!((snap.cap_sol - DEFAULT_CAP_SOL).abs() < 1e-12);
        assert!(
            (snap.lane_buy_sol.leftover - DEFAULT_SIZE_SOL).abs() < 1e-12,
            "legacy 0.5 must not fan out over a 0.15 cap, leftover={}",
            snap.lane_buy_sol.leftover
        );
        assert!((snap.lane_buy_sol.pack_a - DEFAULT_SIZE_SOL).abs() < 1e-12);
        assert!((snap.lane_buy_sol.pack_b - DEFAULT_SIZE_SOL).abs() < 1e-12);
        assert!(!snap.exposure_would_exceed(0.0, snap.size_for_lane(Lane::LeftoverEarly)));
    }
}
