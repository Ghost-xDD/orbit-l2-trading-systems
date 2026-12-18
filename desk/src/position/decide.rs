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
    FadeBurst,
    DumpCluster,
}

impl ExitReason {
    pub fn label(&self) -> &'static str {
        match self {
            ExitReason::FadeBurst => "fade",
            ExitReason::DumpCluster => "dump",
            ExitReason::TpLeg(_) => "tp_leg",
            ExitReason::Trail => "trail",
            ExitReason::MaxHold => "max_hold",
            ExitReason::HardStop => "hard_stop",
            ExitReason::Manual => "manual",
            ExitReason::Tp1Timeout => "tp1_timeout",
        }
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

    if profile.trailing_enabled && m.remaining_tokens > 0.0 {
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
