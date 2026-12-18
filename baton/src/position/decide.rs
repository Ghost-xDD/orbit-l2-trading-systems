use serde::{Deserialize, Serialize};

use crate::types::ExitProfile;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionMarks {
    pub entry_price: f64,
    pub mark_price: f64,
    pub peak_price: f64,
    pub opened_at_unix: i64,
    pub now_unix: i64,
    pub original_tokens: f64,
    pub remaining_tokens: f64,
    pub legs_fired: Vec<bool>,
    pub seatbelt_fired_at_unix: Option<i64>,
    pub metro_peels: u32,
    pub last_metro_at_unix: Option<i64>,
    pub metro_high: Option<f64>,
    #[serde(default)]
    pub runner_tokens: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExitAction {
    None,
    Sell { tokens: f64, reason: ExitReason },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExitReason {
    TpLeg(usize),
    Metro,
    Trail,
    MaxHold,
    HardStop,
    Manual,
    Withdraw,
}

impl ExitReason {
    pub fn label(&self) -> &'static str {
        match self {
            ExitReason::TpLeg(_) => "tp_leg",
            ExitReason::Metro => "metro",
            ExitReason::Trail => "trail",
            ExitReason::MaxHold => "max_hold",
            ExitReason::HardStop => "hard_stop",
            ExitReason::Manual => "manual",
            ExitReason::Withdraw => "withdraw",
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
        let hit_mark = m.mark_price >= trigger_price;
        let hit_timeout = i == 0
            && profile.tp1_timeout_secs.is_some_and(|timeout| {
                m.now_unix >= m.opened_at_unix && (m.now_unix - m.opened_at_unix) as u64 >= timeout
            });
        if hit_mark || hit_timeout {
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

    let seatbelt_fired = m.legs_fired.first().copied().unwrap_or(false);

    if seatbelt_fired {
        if let (Some(metro_secs), Some(metro_sell_pct), Some(metro_max_peels)) = (
            profile.metro_secs,
            profile.metro_sell_pct,
            profile.metro_max_peels,
        ) {
            if m.metro_peels < metro_max_peels {
                if let Some(beat_anchor) = m.last_metro_at_unix.or(m.seatbelt_fired_at_unix) {
                    if m.now_unix >= beat_anchor {
                        let elapsed = (m.now_unix - beat_anchor) as u64;
                        if elapsed >= metro_secs {
                            let metro_high = m.metro_high.unwrap_or(m.peak_price);
                            if m.mark_price > metro_high {
                                let runner = match m.runner_tokens {
                                    Some(r) if r.is_finite() && r > 0.0 => r,
                                    _ => {
                                        let seatbelt = profile
                                            .tp_legs
                                            .first()
                                            .map(|l| l.sell_pct)
                                            .unwrap_or(0.0);
                                        (m.original_tokens * (1.0 - seatbelt / 100.0)).max(0.0)
                                    }
                                };
                                let tokens =
                                    (runner * metro_sell_pct / 100.0).min(m.remaining_tokens);
                                if tokens > 0.0 {
                                    return ExitAction::Sell {
                                        tokens,
                                        reason: ExitReason::Metro,
                                    };
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if seatbelt_fired && profile.trailing_enabled && m.remaining_tokens > 0.0 {
        let trail_floor = m.peak_price * (1.0 - profile.trail_pct / 100.0);
        if m.mark_price <= trail_floor {
            return ExitAction::Sell {
                tokens: m.remaining_tokens,
                reason: ExitReason::Trail,
            };
        }
    }

    ExitAction::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{exit_profile_for_mode, ExitMode};

    fn metro_profile() -> ExitProfile {
        exit_profile_for_mode(ExitMode::Metronome).unwrap()
    }

    fn marks(
        now: i64,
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
            now_unix: now,
            original_tokens: 100.0,
            remaining_tokens: remaining,
            legs_fired,
            seatbelt_fired_at_unix: None,
            metro_peels: 0,
            last_metro_at_unix: None,
            metro_high: None,
            runner_tokens: None,
        }
    }

    fn with_seatbelt(mut m: PositionMarks, fired_at: i64, peak: f64) -> PositionMarks {
        m.legs_fired = vec![true];
        m.seatbelt_fired_at_unix = Some(fired_at);
        m.metro_high = Some(peak);
        m
    }

    #[test]
    fn dud_never_seatbelts_or_trails() {
        let profile = metro_profile();
        assert!(matches!(
            decide_exit(&profile, &marks(10, 1.10, 1.10, 100.0, vec![false])),
            ExitAction::None
        ));
    }

    #[test]
    fn dud_hard_stops_at_minus_35_pct() {
        let profile = metro_profile();
        match decide_exit(&profile, &marks(100, 0.64, 1.00, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::HardStop,
            } => assert!((tokens - 100.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn dud_max_holds_at_3600s() {
        let profile = metro_profile();
        match decide_exit(&profile, &marks(3600, 1.05, 1.05, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::MaxHold,
            } => assert!((tokens - 100.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn seatbelt_at_plus_15_pct_at_t5s() {
        let profile = metro_profile();
        match decide_exit(&profile, &marks(5, 1.15, 1.15, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => assert!((tokens - 50.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn metro_skipped_before_seatbelt() {
        let profile = metro_profile();
        let mut m = marks(25, 1.20, 1.20, 100.0, vec![false]);
        m.seatbelt_fired_at_unix = Some(5);
        m.metro_high = Some(1.15);
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                reason: ExitReason::TpLeg(0),
                ..
            } => {}
            ExitAction::Sell {
                reason: ExitReason::Metro,
                ..
            } => panic!("metro must not fire before seatbelt"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn metro_skipped_before_20s_since_seatbelt() {
        let profile = metro_profile();
        let m = with_seatbelt(marks(24, 1.20, 1.20, 50.0, vec![true]), 5, 1.15);
        assert!(matches!(decide_exit(&profile, &m), ExitAction::None));
    }

    #[test]
    fn metro_skipped_before_20s_since_last_peel() {
        let profile = metro_profile();
        let mut m = with_seatbelt(marks(44, 1.25, 1.25, 42.5, vec![true]), 5, 1.15);
        m.runner_tokens = Some(50.0);
        m.metro_peels = 1;
        m.last_metro_at_unix = Some(25);
        m.metro_high = Some(1.20);
        assert!(matches!(decide_exit(&profile, &m), ExitAction::None));
    }

    #[test]
    fn metro_skipped_when_mark_not_new_high() {
        let profile = metro_profile();
        let m = with_seatbelt(marks(25, 1.15, 1.20, 50.0, vec![true]), 5, 1.15);
        assert!(matches!(decide_exit(&profile, &m), ExitAction::None));
    }

    #[test]
    fn metro_fires_on_new_high_after_20s() {
        let profile = metro_profile();
        let mut m = with_seatbelt(marks(25, 1.20, 1.20, 50.0, vec![true]), 5, 1.15);
        m.runner_tokens = Some(50.0);
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Metro,
            } => assert!((tokens - 7.5).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn third_metro_peel_does_not_fire() {
        let profile = metro_profile();
        let mut m = with_seatbelt(marks(65, 1.50, 1.50, 35.0, vec![true]), 5, 1.15);
        m.runner_tokens = Some(50.0);
        m.metro_peels = 2;
        m.last_metro_at_unix = Some(45);
        m.metro_high = Some(1.40);
        assert!(matches!(decide_exit(&profile, &m), ExitAction::None));
    }

    #[test]
    fn trail_skipped_before_seatbelt() {
        let profile = metro_profile();
        // peak 1.50 → trail floor 1.125; mark 1.10 would trail if armed
        assert!(matches!(
            decide_exit(&profile, &marks(10, 1.10, 1.50, 100.0, vec![false])),
            ExitAction::None
        ));
    }

    #[test]
    fn trail_after_seatbelt_on_25_pct_giveback() {
        let profile = metro_profile();
        let m = with_seatbelt(marks(100, 1.50, 2.0, 50.0, vec![true]), 5, 2.0);
        match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Trail,
            } => assert!((tokens - 50.0).abs() < 1e-9),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn tp1_timeout_does_not_fire_before_45s() {
        let profile = metro_profile();
        assert_eq!(profile.tp1_timeout_secs, Some(45));
        assert!(matches!(
            decide_exit(&profile, &marks(44, 1.05, 1.05, 100.0, vec![false])),
            ExitAction::None
        ));
    }

    #[test]
    fn safety_at_plus_15_sells_half_original() {
        let profile = metro_profile();
        match decide_exit(&profile, &marks(10, 1.15, 1.15, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => assert!(
                (tokens - 50.0).abs() < 1e-9,
                "expected 50% of original, got {tokens}"
            ),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn safety_at_45s_flat_sells_half() {
        let profile = metro_profile();
        match decide_exit(&profile, &marks(45, 1.0, 1.0, 100.0, vec![false])) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::TpLeg(0),
            } => assert!(
                (tokens - 50.0).abs() < 1e-9,
                "expected 50% of original, got {tokens}"
            ),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn safety_does_not_double() {
        let profile = metro_profile();
        let m = with_seatbelt(marks(45, 1.15, 1.15, 50.0, vec![true]), 10, 1.15);
        assert!(
            matches!(decide_exit(&profile, &m), ExitAction::None),
            "safety already fired must not sell again (no second 50% TpLeg(0))"
        );
    }

    #[test]
    fn two_runner_peels_leave_35_original() {
        let profile = metro_profile();
        let mut m = with_seatbelt(marks(25, 1.20, 1.20, 50.0, vec![true]), 5, 1.15);
        m.runner_tokens = Some(50.0);

        let peel1 = match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Metro,
            } => tokens,
            other => panic!("expected first metro peel, got {other:?}"),
        };
        assert!(
            (peel1 - 7.5).abs() < 1e-9,
            "first peel must be 15% of runner, got {peel1}"
        );

        m.remaining_tokens -= peel1;
        m.metro_peels = 1;
        m.last_metro_at_unix = Some(25);
        m.metro_high = Some(1.20);
        m.now_unix = 45;
        m.mark_price = 1.25;
        m.peak_price = 1.25;

        let peel2 = match decide_exit(&profile, &m) {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Metro,
            } => tokens,
            other => panic!("expected second metro peel, got {other:?}"),
        };
        assert!(
            (peel2 - 7.5).abs() < 1e-9,
            "second peel must be 15% of frozen runner, got {peel2}"
        );
        assert!((m.remaining_tokens - peel2 - 35.0).abs() < 1e-9);
    }

    #[test]
    fn withdraw_label_is_withdraw_and_decide_never_returns_it() {
        assert_eq!(ExitReason::Withdraw.label(), "withdraw");
        let profile = metro_profile();
        let cases = [
            marks(10, 1.10, 1.10, 100.0, vec![false]),
            marks(100, 0.64, 1.00, 100.0, vec![false]),
            marks(3600, 1.05, 1.05, 100.0, vec![false]),
            marks(5, 1.15, 1.15, 100.0, vec![false]),
            with_seatbelt(marks(25, 1.20, 1.20, 50.0, vec![true]), 5, 1.15),
            with_seatbelt(marks(100, 1.50, 2.0, 50.0, vec![true]), 5, 2.0),
        ];
        for m in cases {
            if let ExitAction::Sell {
                reason: ExitReason::Withdraw,
                ..
            } = decide_exit(&profile, &m)
            {
                panic!("decide_exit must not return Withdraw");
            }
        }
    }
}
