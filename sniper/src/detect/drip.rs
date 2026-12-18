use crate::detect::desk::never_arm;
use alloy::primitives::{Address, U256};

const MIN_DRIP_WEI: u128 = 400_000_000_000_000_000; // 0.4 ETH
const HOPPER_OUT_MIN_WEI: u128 = 7_000_000_000_000_000_000; // 7 ETH
const FAT_DRIP_WEI: u128 = 8_000_000_000_000_000_000; // 8 ETH

#[derive(Debug, Clone, PartialEq)]
pub enum DripDecision {
    EnableSender { to: Address, eth: f64 },
    WatchHopper { to: Address, eth: f64 },
    Skip(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub enum HopperOut {
    EnableSender { to: Address, eth: f64 },
    Skip(&'static str),
}

pub fn classify_drip(
    from: Address,
    to: Option<Address>,
    value: U256,
    hubs: &[Address],
    already_sender: bool,
) -> DripDecision {
    if !hubs.iter().any(|h| *h == from) {
        return DripDecision::Skip("not hub");
    }
    let Some(to) = to else {
        return DripDecision::Skip("no recipient");
    };
    if already_sender {
        return DripDecision::Skip("already sender");
    }
    if never_arm().contains(&to) {
        return DripDecision::Skip("never-arm destination");
    }
    if value < U256::from(MIN_DRIP_WEI) {
        return DripDecision::Skip("below 0.4 ETH");
    }
    let eth = wei_to_eth(value);
    if value >= U256::from(FAT_DRIP_WEI) {
        return DripDecision::EnableSender { to, eth };
    }
    DripDecision::WatchHopper { to, eth }
}

pub fn classify_hopper_out(
    from_is_hopper: bool,
    to: Option<Address>,
    value: U256,
    already_sender: bool,
) -> HopperOut {
    if !from_is_hopper {
        return HopperOut::Skip("not hopper");
    }
    let Some(to) = to else {
        return HopperOut::Skip("no recipient");
    };
    if already_sender {
        return HopperOut::Skip("already sender");
    }
    if never_arm().contains(&to) {
        return HopperOut::Skip("never-arm destination");
    }
    if value < U256::from(HOPPER_OUT_MIN_WEI) {
        return HopperOut::Skip("below 7 ETH");
    }
    let eth = wei_to_eth(value);
    HopperOut::EnableSender { to, eth }
}

pub fn wei_to_eth(v: U256) -> f64 {
    let wei: u128 = v.try_into().unwrap_or(u128::MAX);
    wei as f64 / 1e18
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::addr;
    use crate::detect::desk::{canonical_hubs, spinner, treasury_7e35, working_cap};

    fn addr7537() -> Address {
        addr("0x7537f316cbe6157e4cdaf869b7a2992291253999")
    }

    fn a88550() -> Address {
        addr("0xa8855064d7701171dfd50e84752fc0fa226bf5d1")
    }

    #[test]
    fn canonical_hubs_match_roster() {
        assert_eq!(
            canonical_hubs(),
            [
                addr("0x8afa869e6fc12a9b93d672cf0b06c87415cac421"),
                addr("0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6"),
                addr("0x5432c5b33248a2e35b805c2d920d93ed63e68124"),
            ]
        );
    }

    #[test]
    fn spinner_29_eth_enables_sender() {
        let d = classify_drip(
            spinner(),
            Some(addr("0x3a92eb68ba58822d6be5d09ca5727fa7796c9823")),
            U256::from(29_000_000_000_000_000_000u128),
            &[spinner()],
            false,
        );
        assert!(matches!(d, DripDecision::EnableSender { eth, .. } if (eth - 29.0).abs() < 1e-9));
    }

    #[test]
    fn spinner_4_eth_watches_hopper() {
        let d = classify_drip(
            spinner(),
            Some(addr("0x3a92eb68ba58822d6be5d09ca5727fa7796c9823")),
            U256::from(4_000_000_000_000_000_000u128),
            &[spinner()],
            false,
        );
        assert!(matches!(d, DripDecision::WatchHopper { eth, .. } if (eth - 4.0).abs() < 1e-9));
    }

    #[test]
    fn spinner_8_eth_to_8569_skips_never_arm() {
        let d = classify_drip(
            spinner(),
            Some(addr("0x8569b6806ac5e569a2cbeba2ef20c99915747279")),
            U256::from(8_000_000_000_000_000_000u128),
            &[spinner()],
            false,
        );
        assert!(matches!(d, DripDecision::Skip("never-arm destination")));
    }

    #[test]
    fn hopper_7_eth_to_619b_skips_never_arm() {
        let d = classify_hopper_out(
            true,
            Some(addr("0x619b26184ea96b3df7b2da39e36f345876bf03f4")),
            U256::from(7_000_000_000_000_000_000u128),
            false,
        );
        assert!(matches!(d, HopperOut::Skip("never-arm destination")));
    }

    #[test]
    fn below_point_four_skips() {
        let d = classify_drip(
            spinner(),
            Some(addr("0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")),
            U256::from(300_000_000_000_000_000u128),
            &[spinner()],
            false,
        );
        assert!(matches!(d, DripDecision::Skip(_)));
    }

    #[test]
    fn aa8985_never_enables() {
        let d = classify_drip(
            working_cap(),
            Some(addr("0xaa89854a44706b4d55430e2246a5ce843a280624")),
            U256::from(8_000_000_000_000_000_000u128),
            &[working_cap()],
            false,
        );
        assert!(matches!(d, DripDecision::Skip("never-arm destination")));
    }

    #[test]
    fn treasury_7e35_36_eth_to_a88550_enables_sender() {
        let d = classify_drip(
            treasury_7e35(),
            Some(a88550()),
            U256::from(36_000_000_000_000_000_000u128),
            &[treasury_7e35()],
            false,
        );
        assert!(matches!(d, DripDecision::EnableSender { to, eth, .. } if to == a88550() && (eth - 36.0).abs() < 1e-9));
    }

    #[test]
    fn treasury_7e35_36_eth_to_fc00_skips_never_arm() {
        let d = classify_drip(
            treasury_7e35(),
            Some(addr("0xfc00aa3b6185e0627543e54de6ec3c5aa57c192e")),
            U256::from(36_000_000_000_000_000_000u128),
            &[treasury_7e35()],
            false,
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
            false,
        );
        assert!(matches!(d, DripDecision::Skip("no recipient")));
    }

    #[test]
    fn hopper_9_25_eth_enables_sender_7537() {
        let d = classify_hopper_out(
            true,
            Some(addr7537()),
            U256::from(9_250_000_000_000_000_000u128),
            false,
        );
        assert_eq!(
            d,
            HopperOut::EnableSender {
                to: addr7537(),
                eth: 9.25
            }
        );
    }

    #[test]
    fn hopper_4_eth_skips_below_7() {
        let d = classify_hopper_out(
            true,
            Some(addr7537()),
            U256::from(4_000_000_000_000_000_000u128),
            false,
        );
        assert!(matches!(d, HopperOut::Skip("below 7 ETH")));
    }
}
