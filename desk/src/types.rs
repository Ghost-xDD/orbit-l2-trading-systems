use alloy::primitives::Address;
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

pub fn desk_default_exit() -> ExitProfile {
    let mut profile = exit_profile_for_mode(ExitMode::Hybrid).expect("hybrid preset");
    profile.tp1_timeout_secs = None;
    profile.max_hold_secs = Some(3600);
    profile
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PointerRole {
    Treasury,
    Operator,
    Helper,
}

impl PointerRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Treasury => "treasury",
            Self::Operator => "operator",
            Self::Helper => "helper",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HopperSource {
    Native,
    Leftover,
    Lifi,
    Relay,
    Manual,
}

impl HopperSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Leftover => "leftover",
            Self::Lifi => "lifi",
            Self::Relay => "relay",
            Self::Manual => "manual",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Leftover => "leftover",
            Self::Lifi => "lifi",
            Self::Relay => "relay",
            Self::Manual => "you",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Venue {
    Instant,
    PonsV1,
    PonsV2,
}

impl Venue {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Instant => "instant",
            Self::PonsV1 => "pons_v1",
            Self::PonsV2 => "pons_v2",
        }
    }

    pub fn from_db(raw: &str) -> anyhow::Result<Self> {
        match raw {
            "instant" => Ok(Self::Instant),
            "pons_v1" => Ok(Self::PonsV1),
            "pons_v2" => Ok(Self::PonsV2),
            other => anyhow::bail!("invalid venue: {other}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HopperConfig {
    pub address: Address,
    pub enabled: bool,
    pub buy_weth: f64,
    pub gas_gwei: Option<f64>,
    pub mode: ExitMode,
    pub exit: ExitProfile,
    pub source: HopperSource,
    pub last_seen_unix: i64,
    pub last_launch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GlobalDefaults {
    pub buy_weth: f64,
    #[serde(default = "default_add_weth")]
    pub add_weth: f64,
    pub gas_gwei: f64,
    pub exit: ExitProfile,
    #[serde(default = "default_ttl_secs")]
    pub ttl_secs: u64,
    #[serde(default = "default_dump_threshold")]
    pub dump_threshold: u32,
    #[serde(default)]
    pub selected_mode: Option<ExitMode>,
}

fn default_add_weth() -> f64 {
    0.003
}

fn default_ttl_secs() -> u64 {
    12 * 3600
}

fn default_dump_threshold() -> u32 {
    3
}

impl Default for GlobalDefaults {
    fn default() -> Self {
        Self {
            buy_weth: 0.003,
            add_weth: 0.003,
            gas_gwei: 0.1,
            exit: desk_default_exit(),
            ttl_secs: 12 * 3600,
            dump_threshold: 3,
            selected_mode: None,
        }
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
    fn desk_default_exit_is_hybrid_without_90s_fuse() {
        let e = desk_default_exit();
        assert!((e.tp_legs[0].sell_pct - 70.0).abs() < 1e-12);
        assert!((e.tp_legs[0].trigger_pct - 18.0).abs() < 1e-12);
        assert_eq!(e.hard_stop_pct, Some(35.0));
        assert!(e.tp1_timeout_secs.is_none());
        assert_eq!(e.max_hold_secs, Some(3600));
        let hybrid = exit_profile_for_mode(ExitMode::Hybrid).unwrap();
        assert_eq!(hybrid.tp1_timeout_secs, Some(90));
        assert_eq!(hybrid.max_hold_secs, Some(480));
    }

    #[test]
    fn default_buy_ttl_dump() {
        let d = GlobalDefaults::default();
        assert!((d.buy_weth - 0.003).abs() < 1e-12);
        assert!((d.add_weth - 0.003).abs() < 1e-12);
        assert_eq!(d.ttl_secs, 12 * 3600);
        assert_eq!(d.dump_threshold, 3);
        assert!(d.exit.tp1_timeout_secs.is_none());
    }

    #[test]
    fn legacy_defaults_json_deserializes_with_ttl_and_dump_defaults() {
        let json = r#"{"buy_weth":0.003,"gas_gwei":0.1,"exit":{"tp_legs":[{"sell_pct":70.0,"trigger_pct":18.0}],"trailing_enabled":true,"trail_pct":25.0,"max_hold_secs":120,"hard_stop_pct":35.0}}"#;
        let d: GlobalDefaults = serde_json::from_str(json).unwrap();
        assert!((d.buy_weth - 0.003).abs() < 1e-12);
        assert!((d.gas_gwei - 0.1).abs() < 1e-12);
        assert_eq!(d.ttl_secs, 12 * 3600);
        assert_eq!(d.dump_threshold, 3);
        assert!((d.add_weth - 0.003).abs() < 1e-12);
    }

    #[test]
    fn hopper_source_badges() {
        assert_eq!(HopperSource::Native.as_str(), "native");
        assert_eq!(HopperSource::Leftover.as_str(), "leftover");
        assert_eq!(HopperSource::Lifi.as_str(), "lifi");
        assert_eq!(HopperSource::Relay.as_str(), "relay");
        assert_eq!(HopperSource::Manual.as_str(), "manual");
        assert_eq!(HopperSource::Native.badge(), "native");
        assert_eq!(HopperSource::Leftover.badge(), "leftover");
        assert_eq!(HopperSource::Lifi.badge(), "lifi");
        assert_eq!(HopperSource::Relay.badge(), "relay");
        assert_eq!(HopperSource::Manual.badge(), "you");
    }
}
