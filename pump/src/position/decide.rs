use crate::types::ExitProfile;

#[derive(Debug, Clone, PartialEq)]
pub struct PositionMarks {
    pub entry_price: f64,
    pub mark_price: f64,
    pub peak_price: f64,
    pub opened_at_unix: i64,
    pub now_unix: i64,
    pub original_tokens: f64,
    pub remaining_tokens: f64,
    pub legs_fired: Vec<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExitAction {
    None,
    Sell { tokens: f64, reason: ExitReason },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExitReason {
    TpLeg(usize),
    Trail,
    MaxHold,
    HardStop,
    Manual,
    Tp1Timeout,
    DeadOpen,
}

impl ExitReason {
    /// Full-exit reasons may sell `balanceOf` instead of the f64 book, so
    /// leftover wei are not stranded. Partial TPs and trail must never do this.
    pub fn sweeps_wallet_balance(&self) -> bool {
        matches!(
            self,
            Self::MaxHold | Self::HardStop | Self::Manual | Self::Tp1Timeout | Self::DeadOpen
        )
    }
}

pub fn decide_exit(profile: &ExitProfile, m: &PositionMarks) -> ExitAction {
    if m.remaining_tokens <= 0.0 {
        return ExitAction::None;
    }

    if let Some(stop_pct) = profile.hard_stop_pct {
        let stop_price = m.entry_price * (1.0 - stop_pct / 100.0);
        if m.mark_price <= stop_price {
            return ExitAction::Sell {
                tokens: m.remaining_tokens,
                reason: ExitReason::HardStop,
            };
        }
    }

    if let (Some(secs), Some(peak_pct)) = (profile.dead_open_secs, profile.dead_open_peak_pct) {
        if m.now_unix >= m.opened_at_unix {
            let held_secs = (m.now_unix - m.opened_at_unix) as u64;
            let printed = m.peak_price >= m.entry_price * (1.0 + peak_pct / 100.0);
            if held_secs >= secs && !printed {
                return ExitAction::Sell {
                    tokens: m.remaining_tokens,
                    reason: ExitReason::DeadOpen,
                };
            }
        }
    }

    if let Some(max_hold) = profile.max_hold_secs {
        if m.now_unix >= m.opened_at_unix {
            let held_secs = (m.now_unix - m.opened_at_unix) as u64;
            if held_secs >= max_hold {
                return ExitAction::Sell {
                    tokens: m.remaining_tokens,
                    reason: ExitReason::MaxHold,
                };
            }
        }
    }

    let held_secs = if m.now_unix >= m.opened_at_unix {
        Some((m.now_unix - m.opened_at_unix) as u64)
    } else {
        None
    };
    let in_quiet = match (profile.tp_quiet_secs, held_secs) {
        (Some(q), Some(held)) => held < q,
        (Some(_), None) => true,
        (None, _) => false,
    };

    if !in_quiet {
        for (i, leg) in profile.tp_legs.iter().enumerate() {
            let fired = m.legs_fired.get(i).copied().unwrap_or(false);
            if fired {
                continue;
            }
            let trigger_price = m.entry_price * (1.0 + leg.trigger_pct / 100.0);
            if m.mark_price >= trigger_price {
                let tokens = (m.original_tokens * leg.sell_pct / 100.0).min(m.remaining_tokens);
                if tokens > 0.0 {
                    return ExitAction::Sell {
                        tokens,
                        reason: ExitReason::TpLeg(i),
                    };
                }
            }
            break;
        }
    }

    if let Some(timeout) = profile.tp1_timeout_secs {
        let tp1_fired = m.legs_fired.first().copied().unwrap_or(false);
        if !tp1_fired && m.now_unix >= m.opened_at_unix {
            let held_secs = (m.now_unix - m.opened_at_unix) as u64;
            if held_secs >= timeout {
                return ExitAction::Sell {
                    tokens: m.remaining_tokens,
                    reason: ExitReason::Tp1Timeout,
                };
            }
        }
    }

    if !in_quiet && profile.trailing_enabled && m.remaining_tokens > 0.0 {
        let reserved: f64 = profile
            .tp_legs
            .iter()
            .enumerate()
            .filter(|(i, _)| !m.legs_fired.get(*i).copied().unwrap_or(false))
            .map(|(_, leg)| leg.sell_pct)
            .sum::<f64>()
            / 100.0
            * m.original_tokens;
        let trailable = (m.remaining_tokens - reserved).max(0.0);
        if trailable > 0.0 {
            let trail_floor = m.peak_price * (1.0 - profile.trail_pct / 100.0);
            if m.mark_price <= trail_floor {
                return ExitAction::Sell {
                    tokens: trailable,
                    reason: ExitReason::Trail,
                };
            }
        }
    }

    ExitAction::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::default_exit_profile;

    fn pulse_profile() -> ExitProfile {
        crate::types::exit_profile_for_mode(crate::types::ExitMode::Pulse).unwrap()
    }

    fn bank_profile() -> ExitProfile {
        crate::types::exit_profile_for_mode(crate::types::ExitMode::Bank).unwrap()
    }

    fn ride_profile() -> ExitProfile {
        crate::types::exit_profile_for_mode(crate::types::ExitMode::Ride).unwrap()
    }

    fn marks(
        held: i64,
        mark: f64,
        peak: f64,
        remaining: f64,
        legs_fired: Vec<bool>,
    ) -> PositionMarks {
        PositionMarks {
            entry_price: 1.0,
            mark_price: mark,
            peak_price: peak,
            opened_at_unix: 0,
            now_unix: held,
            original_tokens: 100.0,
            remaining_tokens: remaining,
            legs_fired,
        }
    }

    #[test]
    fn dead_open_flattens_at_12s_when_peak_under_3_pct() {
        match decide_exit(&pulse_profile(), &marks(12, 1.01, 1.029, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::DeadOpen,
            } => assert!((tokens - 100.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn dead_open_skips_when_peak_hits_3_pct() {
        assert!(matches!(
            decide_exit(&pulse_profile(), &marks(12, 1.01, 1.030, 100.0, vec![false])),
            ExitAction::None
        ));
    }

    #[test]
    fn dead_open_skips_before_12s() {
        assert!(matches!(
            decide_exit(&pulse_profile(), &marks(11, 1.00, 1.00, 100.0, vec![false])),
            ExitAction::None
        ));
    }

    #[test]
    fn hard_stop_beats_dead_open() {
        match decide_exit(&pulse_profile(), &marks(12, 0.65, 1.00, 100.0, vec![false])) {
            ExitAction::Sell {
                reason: ExitReason::HardStop,
                ..
            } => {}
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn dead_open_does_not_fire_after_tp1() {
        assert!(matches!(
            decide_exit(&pulse_profile(), &marks(12, 1.18, 1.18, 30.0, vec![true])),
            ExitAction::None
        ));
    }

    #[test]
    fn hybrid_does_not_dead_open() {
        let hybrid = crate::types::exit_profile_for_mode(crate::types::ExitMode::Hybrid).unwrap();
        assert!(matches!(
            decide_exit(&hybrid, &marks(12, 1.00, 1.00, 100.0, vec![false])),
            ExitAction::None
        ));
    }

    #[test]
    fn only_full_exits_may_sweep_wallet_balance() {
        assert!(ExitReason::MaxHold.sweeps_wallet_balance());
        assert!(ExitReason::HardStop.sweeps_wallet_balance());
        assert!(ExitReason::Manual.sweeps_wallet_balance());
        assert!(ExitReason::Tp1Timeout.sweeps_wallet_balance());
        assert!(ExitReason::DeadOpen.sweeps_wallet_balance());
        assert!(!ExitReason::Trail.sweeps_wallet_balance());
        assert!(!ExitReason::TpLeg(0).sweeps_wallet_balance());
        assert!(!ExitReason::TpLeg(1).sweeps_wallet_balance());
    }

    #[test]
    fn fires_first_tp_leg_at_trigger() {
        let profile = default_exit_profile();
        let legs = vec![false, false];
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.20, // +20%
            peak_price: 1.20,
            opened_at_unix: 0,
            now_unix: 10,
            original_tokens: 100.0,
            remaining_tokens: 100.0,
            legs_fired: legs.clone(),
        };
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => {
                assert!((tokens - 50.0).abs() < 1e-9);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn trailing_fires_on_peak_drawdown_for_remainder() {
        let profile = default_exit_profile();
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.50, // peak was 2.0 → -25%
            peak_price: 2.0,
            opened_at_unix: 0,
            now_unix: 100,
            original_tokens: 100.0,
            remaining_tokens: 20.0, // legs already taken
            legs_fired: vec![true, true],
        };
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Trail,
            } => {
                assert!((tokens - 20.0).abs() < 1e-9);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn trailing_sells_remainder_budget_not_full_bag_before_tp_legs_fire() {
        let profile = default_exit_profile();
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 0.80, // peak 1.10 → -27% (> trail_pct); below TP1 @ 1.20
            peak_price: 1.10,
            opened_at_unix: 0,
            now_unix: 100,
            original_tokens: 100.0,
            remaining_tokens: 100.0,
            legs_fired: vec![false, false],
        };
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Trail,
            } => {
                assert!((tokens - 20.0).abs() < 1e-9);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn trailing_sells_remainder_while_tp2_still_reserved() {
        let profile = default_exit_profile();
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.49, // peak 2.0 → -25.5% (> trail_pct); below TP2 @ 1.50
            peak_price: 2.0,
            opened_at_unix: 0,
            now_unix: 100,
            original_tokens: 100.0,
            remaining_tokens: 50.0,
            legs_fired: vec![true, false],
        };
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Trail,
            } => {
                assert!((tokens - 20.0).abs() < 1e-9);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn max_hold_skips_when_now_before_opened() {
        let mut profile = default_exit_profile();
        profile.max_hold_secs = Some(900);
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.05,
            peak_price: 1.05,
            opened_at_unix: 100,
            now_unix: 50,
            original_tokens: 100.0,
            remaining_tokens: 20.0,
            legs_fired: vec![true, true],
        };
        assert!(matches!(decide_exit(&profile, &m), ExitAction::None));
    }

    #[test]
    fn tp1_timeout_flattens_when_first_leg_not_fired() {
        let profile = crate::types::exit_profile_for_mode(crate::types::ExitMode::Scalp).unwrap();
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.05, // below +18%
            peak_price: 1.05,
            opened_at_unix: 0,
            now_unix: 90,
            original_tokens: 100.0,
            remaining_tokens: 100.0,
            legs_fired: vec![false],
        };
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Tp1Timeout,
            } => assert!((tokens - 100.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn tp1_timeout_does_not_preempt_tp1_fill() {
        let profile = crate::types::exit_profile_for_mode(crate::types::ExitMode::Scalp).unwrap();
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.18,
            peak_price: 1.18,
            opened_at_unix: 0,
            now_unix: 90,
            original_tokens: 100.0,
            remaining_tokens: 100.0,
            legs_fired: vec![false],
        };
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => assert!((tokens - 70.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn tp1_timeout_skipped_after_tp1_fired() {
        let profile = crate::types::exit_profile_for_mode(crate::types::ExitMode::Scalp).unwrap();
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.05,
            peak_price: 1.05,
            opened_at_unix: 0,
            now_unix: 90,
            original_tokens: 100.0,
            remaining_tokens: 30.0,
            legs_fired: vec![true],
        };
        assert!(matches!(decide_exit(&profile, &m), ExitAction::None));
    }

    #[test]
    fn tp1_timeout_skipped_before_deadline() {
        let profile = crate::types::exit_profile_for_mode(crate::types::ExitMode::Scalp).unwrap();
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.05,
            peak_price: 1.05,
            opened_at_unix: 0,
            now_unix: 89,
            original_tokens: 100.0,
            remaining_tokens: 100.0,
            legs_fired: vec![false],
        };
        assert!(matches!(decide_exit(&profile, &m), ExitAction::None));
    }

    #[test]
    fn bank_quiet_blocks_tp1_at_25s() {
        assert!(matches!(
            decide_exit(&bank_profile(), &marks(25, 1.18, 1.18, 100.0, vec![false])),
            ExitAction::None
        ));
    }

    #[test]
    fn bank_fires_tp1_at_26s() {
        match decide_exit(&bank_profile(), &marks(26, 1.18, 1.18, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => assert!((tokens - 70.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn bank_hard_stop_beats_quiet() {
        match decide_exit(&bank_profile(), &marks(10, 0.65, 1.00, 100.0, vec![false])) {
            ExitAction::Sell {
                reason: ExitReason::HardStop,
                ..
            } => {}
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn bank_tp1_timeout_still_flattens_at_90s() {
        match decide_exit(&bank_profile(), &marks(90, 1.05, 1.05, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Tp1Timeout,
            } => assert!((tokens - 100.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn ride_fires_25_pct_at_18_not_70() {
        match decide_exit(&ride_profile(), &marks(26, 1.18, 1.18, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => assert!((tokens - 25.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn ride_at_40_pct_with_tp1_unfired_sells_tp1_only() {
        match decide_exit(&ride_profile(), &marks(26, 1.40, 1.40, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => assert!((tokens - 25.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn ride_timeout_skipped_after_tp1_fired() {
        assert!(matches!(
            decide_exit(&ride_profile(), &marks(90, 1.05, 1.40, 75.0, vec![true, false, false])),
            ExitAction::None
        ));
    }

    #[test]
    fn ride_does_not_flatten_at_90s_without_tp1() {
        assert!(matches!(
            decide_exit(&ride_profile(), &marks(90, 1.13, 1.14, 100.0, vec![false, false, false])),
            ExitAction::None
        ));
    }

    #[test]
    fn quiet_blocks_trail_even_when_25_pct_off_peak() {
        // peak 1.50 → trail floor 1.125; mark 1.10 would trail 30% on bank if not quiet
        assert!(matches!(
            decide_exit(&bank_profile(), &marks(10, 1.10, 1.50, 100.0, vec![false])),
            ExitAction::None
        ));
    }

    #[test]
    fn after_quiet_trail_reserves_unfired_bank_tp1() {
        match decide_exit(&bank_profile(), &marks(26, 1.10, 1.50, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Trail,
            } => assert!((tokens - 30.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn hybrid_still_tps_before_26s() {
        let hybrid = crate::types::exit_profile_for_mode(crate::types::ExitMode::Hybrid).unwrap();
        match decide_exit(&hybrid, &marks(10, 1.18, 1.18, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => assert!((tokens - 70.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn max_hold_force_flats_remainder() {
        let mut profile = default_exit_profile();
        profile.max_hold_secs = Some(900);
        let m = PositionMarks {
            entry_price: 1.0,
            mark_price: 1.05,
            peak_price: 1.05,
            opened_at_unix: 0,
            now_unix: 901,
            original_tokens: 100.0,
            remaining_tokens: 20.0,
            legs_fired: vec![true, true],
        };
        assert!(matches!(
            decide_exit(&profile, &m),
            ExitAction::Sell {
                reason: ExitReason::MaxHold,
                ..
            }
        ));
    }
}
