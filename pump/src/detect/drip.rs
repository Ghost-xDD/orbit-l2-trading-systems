use crate::detect::addr;
use crate::detect::desk::{is_spray_hub, never_arm};
use alloy::primitives::{Address, U256};

const HOPPER_MIN_WEI: u128 = 3_000_000_000_000_000_000; // 3 ETH
const HOPPER_BOUND_WEI: u128 = 8_000_000_000_000_000_000; // 8 ETH

pub fn pons_factory() -> Address {
    addr("0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestStatus {
    Unknown,
    EnabledLeader,
    DisabledLeader,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DripDecision {
    ArmLeader { to: Address, eth: f64 },
    WatchHopper { to: Address, eth: f64 },
    ReenableLeader { to: Address, eth: f64 },
    Skip(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub enum HopperOut {
    ArmLeader { to: Address, eth: f64 },
    ReenableLeader { to: Address, eth: f64 },
    Skip(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub enum LeaderOut {
    WatchHopper { to: Address, eth: f64 },
    ReenableLeader { to: Address, eth: f64 },
    Skip(&'static str),
}

pub fn classify_drip(
    from: Address,
    to: Option<Address>,
    value: U256,
    treasuries: &[Address],
    dest: DestStatus,
) -> DripDecision {
    if is_spray_hub(from) {
        return DripDecision::Skip("spray hub");
    }
    if !treasuries.iter().any(|t| *t == from) {
        return DripDecision::Skip("not treasury");
    }
    let Some(to) = to else {
        return DripDecision::Skip("no recipient");
    };
    match dest {
        DestStatus::EnabledLeader | DestStatus::DisabledLeader => {
            if value >= U256::from(HOPPER_MIN_WEI) && value < U256::from(HOPPER_BOUND_WEI) {
                return DripDecision::ReenableLeader {
                    to,
                    eth: wei_to_eth(value),
                };
            }
            return DripDecision::Skip("leader row");
        }
        DestStatus::Unknown => {}
    }
    if never_arm().contains(&to) {
        return DripDecision::Skip("never-arm destination");
    }
    if value < U256::from(HOPPER_MIN_WEI) {
        return DripDecision::Skip("below 3 ETH");
    }
    let eth = wei_to_eth(value);
    if value >= U256::from(HOPPER_BOUND_WEI) {
        return DripDecision::WatchHopper { to, eth };
    }
    DripDecision::ArmLeader { to, eth }
}

pub fn classify_hopper_out(
    from_is_hopper: bool,
    to: Option<Address>,
    value: U256,
    dest: DestStatus,
) -> HopperOut {
    if !from_is_hopper {
        return HopperOut::Skip("not hopper");
    }
    let Some(to) = to else {
        return HopperOut::Skip("no recipient");
    };
    match dest {
        DestStatus::EnabledLeader | DestStatus::DisabledLeader => {
            if value >= U256::from(HOPPER_MIN_WEI) && value < U256::from(HOPPER_BOUND_WEI) {
                return HopperOut::ReenableLeader {
                    to,
                    eth: wei_to_eth(value),
                };
            }
            return HopperOut::Skip("leader row");
        }
        DestStatus::Unknown => {}
    }
    if never_arm().contains(&to) {
        return HopperOut::Skip("never-arm destination");
    }
    if value < U256::from(HOPPER_MIN_WEI) || value >= U256::from(HOPPER_BOUND_WEI) {
        return HopperOut::Skip("outside 3-8 ETH");
    }
    let eth = wei_to_eth(value);
    HopperOut::ArmLeader { to, eth }
}

pub fn classify_leader_out(
    from_is_leader: bool,
    to: Option<Address>,
    value: U256,
    dest: DestStatus,
) -> LeaderOut {
    if !from_is_leader {
        return LeaderOut::Skip("not leader");
    }
    let Some(to) = to else {
        return LeaderOut::Skip("no recipient");
    };
    match dest {
        DestStatus::EnabledLeader | DestStatus::DisabledLeader => {
            if value >= U256::from(HOPPER_MIN_WEI) && value < U256::from(HOPPER_BOUND_WEI) {
                return LeaderOut::ReenableLeader {
                    to,
                    eth: wei_to_eth(value),
                };
            }
            return LeaderOut::Skip("leader row");
        }
        DestStatus::Unknown => {}
    }
    if never_arm().contains(&to) {
        return LeaderOut::Skip("never-arm destination");
    }
    if value < U256::from(HOPPER_MIN_WEI) {
        return LeaderOut::Skip("below 3 ETH");
    }
    let eth = wei_to_eth(value);
    LeaderOut::WatchHopper { to, eth }
}

pub fn wei_to_eth(v: U256) -> f64 {
    let wei: u128 = v.try_into().unwrap_or(u128::MAX);
    wei as f64 / 1e18
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::desk::{spinner, working_cap};

    fn a37e() -> Address {
        addr("0xa37e33748b54a8bf6b2cbd15f81cf6041c9e7e43")
    }
    fn f208() -> Address {
        addr("0xf2081e1d5e657d63f913f2dfea597a348d4ac239")
    }

    #[test]
    fn eight_afa_29_eth_is_hopper_not_leader() {
        let d = classify_drip(
            spinner(),
            Some(addr("0x3a92eb68ba58822d6be5d09ca5727fa7796c9823")),
            U256::from(29_200_000_000_000_000_000u128),
            &[spinner()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::WatchHopper { eth, .. } if (eth - 29.2).abs() < 1e-9));
    }

    #[test]
    fn eight_afa_4_eth_arms_leader() {
        let d = classify_drip(
            spinner(),
            Some(addr("0x8569b6806ac5e569a2cbeba2ef20c99915747279")),
            U256::from(4_000_000_000_000_000_000u128),
            &[spinner()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::ArmLeader { eth, .. } if (eth - 4.0).abs() < 1e-9));
    }

    #[test]
    fn exactly_8_eth_is_hopper_not_leader() {
        let d = classify_drip(
            spinner(),
            Some(addr("0x1111111111111111111111111111111111111111")),
            U256::from(8_000_000_000_000_000_000u128),
            &[spinner()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::WatchHopper { .. }));
    }

    #[test]
    fn aa8985_never_arms() {
        let d = classify_drip(
            working_cap(),
            Some(addr("0xaa89854a44706b4d55430e2246a5ce843a280624")),
            U256::from(8_000_000_000_000_000_000u128),
            &[working_cap()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::Skip("never-arm destination")));
    }

    #[test]
    fn create_with_empty_to_is_not_a_drip() {
        let d = classify_drip(
            spinner(),
            None,
            U256::from(3_660_000_000_000_000_000u128),
            &[spinner()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::Skip("no recipient")));
    }

    #[test]
    fn hopper_4_eth_out_arms_leader() {
        let d = classify_hopper_out(
            true,
            Some(addr("0x8569b6806ac5e569a2cbeba2ef20c99915747279")),
            U256::from(4_000_000_000_000_000_000u128),
            DestStatus::Unknown,
        );
        assert!(matches!(d, HopperOut::ArmLeader { .. }));
    }

    #[test]
    fn hopper_out_below_3_skips() {
        let d = classify_hopper_out(
            true,
            Some(addr("0x8569b6806ac5e569a2cbeba2ef20c99915747279")),
            U256::from(2_000_000_000_000_000_000u128),
            DestStatus::Unknown,
        );
        assert!(matches!(d, HopperOut::Skip(_)));
    }

    #[test]
    fn five_eth_to_fresh_eoa_arms() {
        let d = classify_drip(
            a37e(),
            Some(f208()),
            U256::from(5_000_000_000_000_000_000u128),
            &[a37e()],
            DestStatus::Unknown,
        );
        assert_eq!(
            d,
            DripDecision::ArmLeader {
                to: f208(),
                eth: 5.0
            }
        );
    }

    #[test]
    fn factory_launch_buy_does_not_arm() {
        let d = classify_drip(
            a37e(),
            Some(pons_factory()),
            U256::from(3_500_000_000_000_000_000u128),
            &[a37e()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::Skip(_)));
    }

    #[test]
    fn one_point_two_eth_spam_does_not_arm() {
        let d = classify_drip(
            a37e(),
            Some(addr("0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")),
            U256::from(1_200_000_000_000_000_000u128),
            &[a37e()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::Skip(_)));
    }

    #[test]
    fn ecb429_spray_does_not_arm_leader() {
        let d = classify_drip(
            crate::detect::ecb429(),
            Some(f208()),
            U256::from(4_000_000_000_000_000_000u128),
            &[crate::detect::ecb429()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::Skip("spray hub")));
    }

    #[test]
    fn leader_leftover_6_eth_watches_hopper() {
        let bag = addr("0x64625ea3e942db812b4d678182942f95c55ef8c4");
        let d = classify_leader_out(
            true,
            Some(bag),
            U256::from(6_570_000_000_000_000_000u128),
            DestStatus::Unknown,
        );
        assert!(matches!(d, LeaderOut::WatchHopper { to, eth } if to == bag && (eth - 6.57).abs() < 1e-9));
    }

    #[test]
    fn leader_leftover_below_3_skips() {
        let d = classify_leader_out(
            true,
            Some(addr("0x64625ea3e942db812b4d678182942f95c55ef8c4")),
            U256::from(240_000_000_000_000_000u128),
            DestStatus::Unknown,
        );
        assert!(matches!(d, LeaderOut::Skip(_)));
    }

    #[test]
    fn hopper_that_is_also_leader_does_not_arm_from_hopper_out() {
        let d = classify_hopper_out(
            false,
            Some(addr("0x3a92eb68ba58822d6be5d09ca5727fa7796c9823")),
            U256::from(3_680_000_000_000_000_000u128),
            DestStatus::Unknown,
        );
        assert!(matches!(d, HopperOut::Skip("not hopper")));
    }

    #[test]
    fn below_point_four_does_not_arm() {
        let d = classify_drip(
            a37e(),
            Some(f208()),
            U256::from(300_000_000_000_000_000u128),
            &[a37e()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::Skip(_)));
    }

    #[test]
    fn not_treasury_skips() {
        let d = classify_drip(
            f208(),
            Some(addr("0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")),
            U256::from(5_000_000_000_000_000_000u128),
            &[a37e()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::Skip("not treasury")));
    }

    #[test]
    fn enabled_leader_inbound_3_8_reenables() {
        let d = classify_drip(
            a37e(),
            Some(f208()),
            U256::from(5_000_000_000_000_000_000u128),
            &[a37e()],
            DestStatus::EnabledLeader,
        );
        assert!(matches!(d, DripDecision::ReenableLeader { .. }));
    }

    #[test]
    fn enabled_leader_10_eth_still_skips() {
        let d = classify_drip(
            a37e(),
            Some(f208()),
            U256::from(10_000_000_000_000_000_000u128),
            &[a37e()],
            DestStatus::EnabledLeader,
        );
        assert!(matches!(d, DripDecision::Skip("leader row")));
    }

    #[test]
    fn disabled_leader_inbound_3_8_reenables() {
        let d = classify_hopper_out(
            true,
            Some(f208()),
            U256::from(4_000_000_000_000_000_000u128),
            DestStatus::DisabledLeader,
        );
        assert!(matches!(d, HopperOut::ReenableLeader { .. }));
    }

    #[test]
    fn disabled_leader_10_eth_does_not_hopper_watch() {
        let d = classify_leader_out(
            true,
            Some(f208()),
            U256::from(10_000_000_000_000_000_000u128),
            DestStatus::DisabledLeader,
        );
        assert!(matches!(d, LeaderOut::Skip("leader row")));
    }

    #[test]
    fn spray_hub_still_skips() {
        let d = classify_drip(
            crate::detect::ecb429(),
            Some(f208()),
            U256::from(4_000_000_000_000_000_000u128),
            &[crate::detect::ecb429()],
            DestStatus::Unknown,
        );
        assert!(matches!(d, DripDecision::Skip("spray hub")));
    }
}
