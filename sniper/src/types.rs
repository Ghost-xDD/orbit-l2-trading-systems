use alloy::primitives::Address;
use chrono::{DateTime, Utc};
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
        },
        ExitMode::Trim => ExitProfile {
            tp_legs: vec![tp_leg(40.0, 15.0), tp_leg(20.0, 25.0), tp_leg(15.0, 40.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(600),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: None,
        },
        ExitMode::Hybrid => ExitProfile {
            tp_legs: vec![tp_leg(70.0, 18.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(480),
            hard_stop_pct: Some(35.0),
            tp1_timeout_secs: Some(90),
        },
        ExitMode::Runner => ExitProfile {
            tp_legs: vec![tp_leg(30.0, 19.0), tp_leg(25.0, 73.0)],
            trailing_enabled: true,
            trail_pct: 25.0,
            max_hold_secs: Some(1800),
            hard_stop_pct: Some(40.0),
            tp1_timeout_secs: None,
        },
    };
    profile.validate()?;
    Ok(profile)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SenderConfig {
    pub address: Address,
    pub enabled: bool,
    pub buy_weth: f64,
    pub gas_gwei: Option<f64>,
    pub mode: ExitMode,
    pub exit: ExitProfile,
    #[serde(default)]
    pub source: SenderSource,
    #[serde(default)]
    pub drip_from: Option<Address>,
    #[serde(default)]
    pub drip_eth: Option<f64>,
    #[serde(default)]
    pub last_event: Option<String>,
    #[serde(default)]
    pub armed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SenderSource {
    Hub,
    Drip,
    Manual,
}

impl SenderSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hub => "hub",
            Self::Drip => "drip",
            Self::Manual => "manual",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Hub => "hub",
            Self::Drip => "drip",
            Self::Manual => "you",
        }
    }
}

impl Default for SenderSource {
    fn default() -> Self {
        Self::Manual
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HubConfig {
    pub address: Address,
    pub enabled: bool,
    pub label: String,
    #[serde(default)]
    pub last_out_at: Option<DateTime<Utc>>,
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
    pub created_at: DateTime<Utc>,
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
            buy_weth: 0.05,
            gas_gwei: 0.1,
            exit: default_exit_profile(),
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
    use chrono::Utc;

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
        assert_eq!(hybrid.max_hold_secs, Some(480));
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
    fn sender_config_missing_new_fields_deserializes_with_manual_defaults() {
        let sender: SenderConfig = serde_json::from_str(
            r#"{
                "address":"0x1111111111111111111111111111111111111111",
                "enabled":true,
                "buy_weth":0.25,
                "gas_gwei":0.5,
                "mode":"custom",
                "exit":{
                    "tp_legs":[{"sell_pct":50.0,"trigger_pct":20.0}],
                    "trailing_enabled":true,
                    "trail_pct":25.0,
                    "max_hold_secs":900,
                    "hard_stop_pct":null,
                    "tp1_timeout_secs":null
                }
            }"#,
        )
        .unwrap();
        assert_eq!(sender.source, SenderSource::Manual);
        assert_eq!(sender.drip_from, None);
        assert_eq!(sender.drip_eth, None);
        assert_eq!(sender.last_event, None);
        assert_eq!(sender.armed_at, None);
    }

    #[test]
    fn sender_source_badge_defaults_match_operator_ui() {
        assert_eq!(SenderSource::default(), SenderSource::Manual);
        assert_eq!(SenderSource::Manual.badge(), "you");
        assert_eq!(SenderSource::Drip.badge(), "drip");
        assert_eq!(SenderSource::Hub.badge(), "hub");
    }

    #[test]
    fn hopper_row_round_trips_timestamp() {
        let now = Utc::now();
        let row = HopperRow {
            address: Address::from([7u8; 20]),
            via: "spinner".to_owned(),
            drip_eth: 0.12,
            created_at: now,
        };
        assert_eq!(row.created_at, now);
    }
}
