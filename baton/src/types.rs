use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TpLeg {
    pub sell_pct: f64,
    pub trigger_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExitProfile {
    pub tp_legs: Vec<TpLeg>,
    pub trailing_enabled: bool,
    pub trail_pct: f64,
    pub max_hold_secs: Option<u64>,
    pub hard_stop_pct: Option<f64>,
    #[serde(default)]
    pub tp1_timeout_secs: Option<u64>,
    #[serde(default)]
    pub metro_secs: Option<u64>,
    #[serde(default)]
    pub metro_sell_pct: Option<f64>,
    #[serde(default)]
    pub metro_max_peels: Option<u32>,
}

impl ExitProfile {
    pub fn validate(&self) -> anyhow::Result<()> {
        let sum: f64 = self.tp_legs.iter().map(|l| l.sell_pct).sum();
        if !sum.is_finite() || sum > 100.0 + 1e-9 {
            anyhow::bail!("tp_legs sell_pct sum {sum} > 100");
        }
        let mut previous_trigger = None;
        for leg in &self.tp_legs {
            if !leg.sell_pct.is_finite()
                || leg.sell_pct <= 0.0
                || leg.sell_pct > 100.0
                || !leg.trigger_pct.is_finite()
                || leg.trigger_pct <= 0.0
            {
                anyhow::bail!("tp leg sell must be in (0, 100] and trigger must be finite > 0");
            }
            if previous_trigger.is_some_and(|previous| leg.trigger_pct <= previous) {
                anyhow::bail!("tp leg triggers must be strictly increasing");
            }
            previous_trigger = Some(leg.trigger_pct);
        }
        if !self.trail_pct.is_finite()
            || self.trail_pct < 0.0
            || self.trail_pct > 100.0
            || (self.trailing_enabled && self.trail_pct == 0.0)
        {
            anyhow::bail!("trail_pct must be in [0, 100] and > 0 when trailing enabled");
        }
        if let Some(hard_stop_pct) = self.hard_stop_pct {
            if !hard_stop_pct.is_finite() || hard_stop_pct <= 0.0 || hard_stop_pct > 100.0 {
                anyhow::bail!("hard_stop_pct must be in (0, 100]");
            }
        }
        if self.max_hold_secs == Some(0) {
            anyhow::bail!("max_hold_secs must be > 0 when set");
        }
        if self.tp1_timeout_secs == Some(0) {
            anyhow::bail!("tp1_timeout_secs must be > 0 when set");
        }
        match (self.metro_secs, self.metro_sell_pct, self.metro_max_peels) {
            (None, None, None) => {}
            (Some(secs), Some(sell), Some(max_peels)) => {
                if secs == 0 {
                    anyhow::bail!("metro_secs must be > 0 when set");
                }
                if !sell.is_finite() || sell <= 0.0 || sell > 100.0 {
                    anyhow::bail!("metro_sell_pct must be in (0, 100] when set");
                }
                if max_peels == 0 {
                    anyhow::bail!("metro_max_peels must be > 0 when set");
                }
                if let Some(seatbelt) = self.tp_legs.first() {
                    // metro_sell_pct is of frozen runner (remaining after seatbelt), not original.
                    let runner_pct = (100.0 - seatbelt.sell_pct).max(0.0);
                    let metro_of_original = f64::from(max_peels) * (sell / 100.0) * runner_pct;
                    let metro_total = seatbelt.sell_pct + metro_of_original;
                    if metro_total > 100.0 + 1e-9 {
                        anyhow::bail!("seatbelt + metro peels exceed 100%: {metro_total}");
                    }
                }
            }
            _ => anyhow::bail!(
                "metro_secs, metro_sell_pct, metro_max_peels must all be set or all unset"
            ),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExitMode {
    Custom,
    Metronome,
}

impl ExitMode {
    pub fn is_preset(self) -> bool {
        !matches!(self, Self::Custom)
    }
}

fn tp_leg(sell_pct: f64, trigger_pct: f64) -> TpLeg {
    TpLeg {
        sell_pct,
        trigger_pct,
    }
}

pub fn exit_profile_for_mode(mode: ExitMode) -> anyhow::Result<ExitProfile> {
    let profile = match mode {
        ExitMode::Custom => anyhow::bail!("custom has no preset"),
        ExitMode::Metronome => ExitProfile {
            tp_legs: vec![tp_leg(50.0, 15.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(3600),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: Some(45),
            metro_secs: Some(20),
            metro_sell_pct: Some(15.0),
            metro_max_peels: Some(2),
        },
    };
    profile.validate()?;
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metronome_preset_matches_spec_table() {
        let p = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        assert_eq!(p.tp_legs.len(), 1);
        assert!((p.tp_legs[0].sell_pct - 50.0).abs() < 1e-9);
        assert!((p.tp_legs[0].trigger_pct - 15.0).abs() < 1e-9);
        assert_eq!(p.metro_secs, Some(20));
        assert!((p.metro_sell_pct.unwrap() - 15.0).abs() < 1e-9);
        assert_eq!(p.metro_max_peels, Some(2));
        assert!(p.trailing_enabled);
        assert!((p.trail_pct - 25.0).abs() < 1e-9);
        assert_eq!(p.hard_stop_pct, Some(35.0));
        assert_eq!(p.max_hold_secs, Some(3600));
        assert_eq!(p.tp1_timeout_secs, Some(45));
    }

    #[test]
    fn metro_fields_all_set_or_all_unset() {
        let mut p = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        p.metro_secs = None;
        assert!(p.validate().is_err());

        p = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        p.metro_sell_pct = None;
        assert!(p.validate().is_err());
    }

    #[test]
    fn metro_budget_with_seatbelt_does_not_exceed_100() {
        let p = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        p.validate().unwrap();
        let seatbelt = p.tp_legs[0].sell_pct;
        let runner = 100.0 - seatbelt;
        let peels =
            f64::from(p.metro_max_peels.unwrap()) * (p.metro_sell_pct.unwrap() / 100.0) * runner;
        let residual = 100.0 - seatbelt - peels;
        assert!((seatbelt - 50.0).abs() < 1e-9);
        assert!((peels - 15.0).abs() < 1e-9);
        assert!((residual - 35.0).abs() < 1e-9);
    }

    #[test]
    fn metro_sell_pct_is_of_runner_not_original() {
        let mut p = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        p.tp_legs[0].sell_pct = 90.0;
        p.metro_max_peels = Some(1);
        p.metro_sell_pct = Some(50.0);
        // original-based budget would be 90+50=140 and fail; runner-based is 90+5=95.
        p.validate().unwrap();
    }

    #[test]
    fn custom_has_no_preset() {
        assert!(exit_profile_for_mode(ExitMode::Custom).is_err());
    }
}
