use alloy::primitives::Address;
use chrono::DateTime;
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
    pub tp_quiet_secs: Option<u64>,
    #[serde(default)]
    pub dead_open_secs: Option<u64>,
    #[serde(default)]
    pub dead_open_peak_pct: Option<f64>,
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
        if self.tp_quiet_secs == Some(0) {
            anyhow::bail!("tp_quiet_secs must be > 0 when set");
        }
        if let (Some(quiet), Some(timeout)) = (self.tp_quiet_secs, self.tp1_timeout_secs) {
            if quiet >= timeout {
                anyhow::bail!("tp_quiet_secs must be < tp1_timeout_secs when both set");
            }
        }
        match (self.dead_open_secs, self.dead_open_peak_pct) {
            (None, None) => {}
            (Some(secs), Some(pct)) => {
                if secs == 0 {
                    anyhow::bail!("dead_open_secs must be > 0 when set");
                }
                if !pct.is_finite() || pct <= 0.0 || pct > 100.0 {
                    anyhow::bail!("dead_open_peak_pct must be in (0, 100]");
                }
            }
            _ => anyhow::bail!(
                "dead_open_secs and dead_open_peak_pct must both be set or both unset"
            ),
        }
        Ok(())
    }
}

pub fn default_exit_profile() -> ExitProfile {
    ExitProfile {
        tp_legs: vec![
            TpLeg {
                sell_pct: 50.0,
                trigger_pct: 20.0,
            },
            TpLeg {
                sell_pct: 30.0,
                trigger_pct: 50.0,
            },
        ],
        trailing_enabled: true,
        trail_pct: 25.0,
        max_hold_secs: Some(900),
        hard_stop_pct: None,
        tp1_timeout_secs: None,
        tp_quiet_secs: None,
        dead_open_secs: None,
        dead_open_peak_pct: None,
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExitMode {
    Custom,
    Scalp,
    Trim,
    Hybrid,
    Runner,
    Bank,
    Ride,
    Pulse,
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
        ExitMode::Scalp => ExitProfile {
            tp_legs: vec![tp_leg(70.0, 18.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(120),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: Some(90),
            tp_quiet_secs: None,
            dead_open_secs: None,
            dead_open_peak_pct: None,
        },
        ExitMode::Trim => ExitProfile {
            tp_legs: vec![tp_leg(40.0, 15.0), tp_leg(20.0, 25.0), tp_leg(15.0, 40.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(600),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: None,
            tp_quiet_secs: None,
            dead_open_secs: None,
            dead_open_peak_pct: None,
        },
        ExitMode::Hybrid => ExitProfile {
            tp_legs: vec![tp_leg(70.0, 18.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(240),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: Some(90),
            tp_quiet_secs: None,
            dead_open_secs: None,
            dead_open_peak_pct: None,
        },
        ExitMode::Runner => ExitProfile {
            tp_legs: vec![tp_leg(30.0, 19.0), tp_leg(25.0, 73.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(1800),
            hard_stop_pct: Some(40.0),
            tp1_timeout_secs: None,
            tp_quiet_secs: None,
            dead_open_secs: None,
            dead_open_peak_pct: None,
        },
        ExitMode::Bank => ExitProfile {
            tp_legs: vec![tp_leg(70.0, 18.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(480),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: Some(90),
            tp_quiet_secs: Some(26),
            dead_open_secs: None,
            dead_open_peak_pct: None,
        },
        ExitMode::Ride => ExitProfile {
            tp_legs: vec![tp_leg(25.0, 18.0), tp_leg(25.0, 40.0), tp_leg(25.0, 80.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(480),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: None,
            tp_quiet_secs: Some(26),
            dead_open_secs: None,
            dead_open_peak_pct: None,
        },
        ExitMode::Pulse => ExitProfile {
            tp_legs: vec![tp_leg(70.0, 18.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(480),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: Some(90),
            tp_quiet_secs: None,
            dead_open_secs: Some(12),
            dead_open_peak_pct: Some(3.0),
        },
    };
    profile.validate()?;
    Ok(profile)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LeaderSource {
    Seed,
    Drip,
    Manual,
    Callback,
}

impl LeaderSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Seed => "seed",
            Self::Drip => "drip",
            Self::Manual => "manual",
            Self::Callback => "callback",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Seed => "seed",
            Self::Drip => "drip",
            Self::Manual => "you",
            Self::Callback => "cb",
        }
    }
}

impl Default for LeaderSource {
    fn default() -> Self {
        Self::Seed
    }
}

/// Watched copy target. API/dashboard call these leaders; the SQLite table
/// is still `senders` (copied from sniper).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SenderConfig {
    pub address: Address,
    pub enabled: bool,
    pub buy_weth: f64,
    pub gas_gwei: Option<f64>,
    pub mode: ExitMode,
    pub exit: ExitProfile,
    #[serde(default)]
    pub source: LeaderSource,
    #[serde(default)]
    pub drip_from: Option<Address>,
    #[serde(default)]
    pub drip_eth: Option<f64>,
    #[serde(default)]
    pub last_event: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallbackSink {
    pub address: Address,
    pub enabled: bool,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreasuryConfig {
    pub address: Address,
    pub enabled: bool,
    pub label: String,
    #[serde(default)]
    pub last_out_at: Option<DateTime<chrono::Utc>>,
    #[serde(default)]
    pub last_out_eth: Option<f64>,
    #[serde(default)]
    pub last_out_to: Option<Address>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HopperRow {
    pub address: Address,
    pub via: String,
    pub drip_eth: f64,
    pub inherit_mode: Option<ExitMode>,
    pub created_at: DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GlobalDefaults {
    pub buy_weth: f64,
    pub gas_gwei: f64,
    pub exit: ExitProfile,
}

impl Default for GlobalDefaults {
    fn default() -> Self {
        Self {
            buy_weth: 0.005,
            gas_gwei: 0.1,
            exit: exit_profile_for_mode(ExitMode::Hybrid).expect("hybrid preset"),
        }
    }
}

impl GlobalDefaults {
    pub fn auto_arm_from_drips_default() -> bool {
        true
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DetectSource {
    Feed,
    Rpc,
}

impl DetectSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feed => "feed",
            Self::Rpc => "rpc",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_exit_profile_matches_spec() {
        let e = default_exit_profile();
        assert_eq!(e.tp_legs.len(), 2);
        assert!((e.tp_legs[0].sell_pct - 50.0).abs() < 1e-9);
        assert!((e.tp_legs[0].trigger_pct - 20.0).abs() < 1e-9);
        assert!((e.tp_legs[1].sell_pct - 30.0).abs() < 1e-9);
        assert!((e.tp_legs[1].trigger_pct - 50.0).abs() < 1e-9);
        assert!(e.trailing_enabled);
        assert!((e.trail_pct - 25.0).abs() < 1e-9);
        assert_eq!(e.max_hold_secs, Some(900));
        assert!(e.hard_stop_pct.is_none());
    }

    #[test]
    fn exit_profile_rejects_legs_over_100() {
        let mut e = default_exit_profile();
        e.tp_legs = vec![
            TpLeg {
                sell_pct: 60.0,
                trigger_pct: 10.0,
            },
            TpLeg {
                sell_pct: 50.0,
                trigger_pct: 20.0,
            },
        ];
        assert!(e.validate().is_err());
    }

    #[test]
    fn exit_profile_rejects_non_finite_unbounded_and_unordered_values() {
        let mut non_finite = default_exit_profile();
        non_finite.tp_legs[0].sell_pct = f64::NAN;
        assert!(non_finite.validate().is_err());

        let mut unbounded_sell = default_exit_profile();
        unbounded_sell.tp_legs[0].sell_pct = 101.0;
        assert!(unbounded_sell.validate().is_err());

        let mut unordered = default_exit_profile();
        unordered.tp_legs[1].trigger_pct = unordered.tp_legs[0].trigger_pct;
        assert!(unordered.validate().is_err());

        let mut unbounded_trail = default_exit_profile();
        unbounded_trail.trail_pct = 101.0;
        assert!(unbounded_trail.validate().is_err());

        let mut invalid_disabled_trail = default_exit_profile();
        invalid_disabled_trail.trailing_enabled = false;
        invalid_disabled_trail.trail_pct = -1.0;
        assert!(invalid_disabled_trail.validate().is_err());

        let mut unbounded_stop = default_exit_profile();
        unbounded_stop.hard_stop_pct = Some(101.0);
        assert!(unbounded_stop.validate().is_err());

        let mut zero_hold = default_exit_profile();
        zero_hold.max_hold_secs = Some(0);
        assert!(zero_hold.validate().is_err());
    }

    #[test]
    fn scalp_preset_recovers_at_least_80_percent_of_cost_at_tp1() {
        let e = exit_profile_for_mode(ExitMode::Scalp).unwrap();
        assert!((e.tp_legs[0].sell_pct - 70.0).abs() < 1e-9);
        assert!((e.tp_legs[0].trigger_pct - 18.0).abs() < 1e-9);
        let recovered = e.tp_legs[0].sell_pct / 100.0 * (1.0 + e.tp_legs[0].trigger_pct / 100.0);
        assert!(recovered >= 0.80);
        assert_eq!(e.max_hold_secs, Some(120));
        assert_eq!(e.tp1_timeout_secs, Some(90));
        assert_eq!(e.hard_stop_pct, Some(35.0));
        assert!(e.trailing_enabled);
        assert!((e.trail_pct - 25.0).abs() < 1e-9);
        e.validate().unwrap();
    }

    #[test]
    fn hybrid_matches_scalp_recovery_with_longer_hold() {
        let scalp = exit_profile_for_mode(ExitMode::Scalp).unwrap();
        let hybrid = exit_profile_for_mode(ExitMode::Hybrid).unwrap();
        assert_eq!(hybrid.tp_legs, scalp.tp_legs);
        assert_eq!(hybrid.tp1_timeout_secs, Some(90));
        assert_eq!(hybrid.max_hold_secs, Some(240));
        assert!(scalp.dead_open_secs.is_none());
        assert!(scalp.dead_open_peak_pct.is_none());
        assert!(hybrid.dead_open_secs.is_none());
        assert!(hybrid.dead_open_peak_pct.is_none());
        assert!(scalp.tp_quiet_secs.is_none());
        assert!(hybrid.tp_quiet_secs.is_none());
        hybrid.validate().unwrap();
    }

    #[test]
    fn trim_and_runner_presets_validate() {
        let trim = exit_profile_for_mode(ExitMode::Trim).unwrap();
        assert_eq!(trim.tp_legs.len(), 3);
        assert!((trim.tp_legs[0].sell_pct - 40.0).abs() < 1e-9);
        assert!((trim.tp_legs[0].trigger_pct - 15.0).abs() < 1e-9);
        assert!((trim.tp_legs[1].sell_pct - 20.0).abs() < 1e-9);
        assert!((trim.tp_legs[1].trigger_pct - 25.0).abs() < 1e-9);
        assert!((trim.tp_legs[2].sell_pct - 15.0).abs() < 1e-9);
        assert!((trim.tp_legs[2].trigger_pct - 40.0).abs() < 1e-9);
        assert_eq!(trim.max_hold_secs, Some(600));
        assert!(trim.tp1_timeout_secs.is_none());
        trim.validate().unwrap();

        let runner = exit_profile_for_mode(ExitMode::Runner).unwrap();
        assert!((runner.tp_legs[0].sell_pct - 30.0).abs() < 1e-9);
        assert!((runner.tp_legs[0].trigger_pct - 19.0).abs() < 1e-9);
        assert!((runner.tp_legs[1].sell_pct - 25.0).abs() < 1e-9);
        assert!((runner.tp_legs[1].trigger_pct - 73.0).abs() < 1e-9);
        assert_eq!(runner.max_hold_secs, Some(1800));
        assert_eq!(runner.hard_stop_pct, Some(40.0));
        assert!(runner.tp1_timeout_secs.is_none());
        runner.validate().unwrap();
    }

    #[test]
    fn custom_has_no_preset() {
        assert!(exit_profile_for_mode(ExitMode::Custom).is_err());
    }

    #[test]
    fn exit_profile_rejects_zero_tp1_timeout() {
        let mut e = default_exit_profile();
        e.tp1_timeout_secs = Some(0);
        assert!(e.validate().is_err());
    }

    #[test]
    fn missing_tp1_timeout_deserializes_as_none() {
        let e: ExitProfile = serde_json::from_str(
            r#"{"tp_legs":[{"sell_pct":50.0,"trigger_pct":20.0}],"trailing_enabled":true,"trail_pct":25.0,"max_hold_secs":900,"hard_stop_pct":null}"#,
        )
        .unwrap();
        assert!(e.tp1_timeout_secs.is_none());
    }

    #[test]
    fn bank_is_hybrid_plus_26s_quiet() {
        let hybrid = exit_profile_for_mode(ExitMode::Hybrid).unwrap();
        let bank = exit_profile_for_mode(ExitMode::Bank).unwrap();
        assert_eq!(bank.tp_legs, hybrid.tp_legs);
        assert_eq!(bank.tp1_timeout_secs, Some(90));
        assert_eq!(bank.max_hold_secs, Some(480));
        assert_eq!(bank.hard_stop_pct, Some(35.0));
        assert!(bank.trailing_enabled);
        assert!((bank.trail_pct - 25.0).abs() < 1e-9);
        assert_eq!(bank.tp_quiet_secs, Some(26));
        bank.validate().unwrap();
        assert!(ExitMode::Bank.is_preset());
    }

    #[test]
    fn ride_portions_18_40_80_with_26s_quiet() {
        let ride = exit_profile_for_mode(ExitMode::Ride).unwrap();
        assert_eq!(ride.tp_legs.len(), 3);
        assert!((ride.tp_legs[0].sell_pct - 25.0).abs() < 1e-9);
        assert!((ride.tp_legs[0].trigger_pct - 18.0).abs() < 1e-9);
        assert!((ride.tp_legs[1].sell_pct - 25.0).abs() < 1e-9);
        assert!((ride.tp_legs[1].trigger_pct - 40.0).abs() < 1e-9);
        assert!((ride.tp_legs[2].sell_pct - 25.0).abs() < 1e-9);
        assert!((ride.tp_legs[2].trigger_pct - 80.0).abs() < 1e-9);
        assert_eq!(ride.tp_quiet_secs, Some(26));
        assert!(ride.tp1_timeout_secs.is_none());
        assert_eq!(ride.max_hold_secs, Some(480));
        assert_eq!(ride.hard_stop_pct, Some(35.0));
        assert!(ride.trailing_enabled);
        assert!((ride.trail_pct - 25.0).abs() < 1e-9);
        ride.validate().unwrap();
        assert!(ExitMode::Ride.is_preset());
    }

    #[test]
    fn exit_profile_rejects_invalid_tp_quiet() {
        let mut zero = default_exit_profile();
        zero.tp_quiet_secs = Some(0);
        assert!(zero.validate().is_err());

        let mut quiet_ge_timeout = default_exit_profile();
        quiet_ge_timeout.tp_quiet_secs = Some(90);
        quiet_ge_timeout.tp1_timeout_secs = Some(90);
        assert!(quiet_ge_timeout.validate().is_err());

        let mut quiet_gt_timeout = default_exit_profile();
        quiet_gt_timeout.tp_quiet_secs = Some(100);
        quiet_gt_timeout.tp1_timeout_secs = Some(90);
        assert!(quiet_gt_timeout.validate().is_err());
    }

    #[test]
    fn missing_tp_quiet_deserializes_as_none() {
        let e: ExitProfile = serde_json::from_str(
            r#"{"tp_legs":[{"sell_pct":50.0,"trigger_pct":20.0}],"trailing_enabled":true,"trail_pct":25.0,"max_hold_secs":900,"hard_stop_pct":null}"#,
        )
        .unwrap();
        assert!(e.tp_quiet_secs.is_none());
    }

    #[test]
    fn pulse_is_hybrid_plus_dead_open_and_8m_hold() {
        let hybrid = exit_profile_for_mode(ExitMode::Hybrid).unwrap();
        let pulse = exit_profile_for_mode(ExitMode::Pulse).unwrap();
        assert_eq!(pulse.tp_legs, hybrid.tp_legs);
        assert_eq!(pulse.tp1_timeout_secs, Some(90));
        assert_eq!(pulse.max_hold_secs, Some(480));
        assert_eq!(pulse.hard_stop_pct, Some(35.0));
        assert!(pulse.trailing_enabled);
        assert!((pulse.trail_pct - 25.0).abs() < 1e-9);
        assert_eq!(pulse.dead_open_secs, Some(12));
        assert_eq!(pulse.dead_open_peak_pct, Some(3.0));
        pulse.validate().unwrap();
        assert!(ExitMode::Pulse.is_preset());
    }

    #[test]
    fn exit_profile_rejects_partial_or_invalid_dead_open() {
        let mut only_secs = default_exit_profile();
        only_secs.dead_open_secs = Some(12);
        assert!(only_secs.validate().is_err());

        let mut only_pct = default_exit_profile();
        only_pct.dead_open_peak_pct = Some(3.0);
        assert!(only_pct.validate().is_err());

        let mut zero_secs = default_exit_profile();
        zero_secs.dead_open_secs = Some(0);
        zero_secs.dead_open_peak_pct = Some(3.0);
        assert!(zero_secs.validate().is_err());

        let mut bad_pct = default_exit_profile();
        bad_pct.dead_open_secs = Some(12);
        bad_pct.dead_open_peak_pct = Some(0.0);
        assert!(bad_pct.validate().is_err());
    }

    #[test]
    fn missing_dead_open_deserializes_as_none() {
        let e: ExitProfile = serde_json::from_str(
            r#"{"tp_legs":[{"sell_pct":50.0,"trigger_pct":20.0}],"trailing_enabled":true,"trail_pct":25.0,"max_hold_secs":900,"hard_stop_pct":null}"#,
        )
        .unwrap();
        assert!(e.dead_open_secs.is_none());
        assert!(e.dead_open_peak_pct.is_none());
    }

    #[test]
    fn callback_source_badge_is_cb() {
        assert_eq!(LeaderSource::Callback.as_str(), "callback");
        assert_eq!(LeaderSource::Callback.badge(), "cb");
    }
}
