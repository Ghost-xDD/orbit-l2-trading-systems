use alloy::primitives::{Address, U256};

pub fn never_arm() -> Vec<Address> {
    crate::config::never_arm_book()
}

pub fn is_never_arm(addr: Address) -> bool {
    never_arm().contains(&addr)
}

pub fn eth_wei(eth: f64) -> U256 {
    U256::from((eth * 1e18).round() as u128)
}

pub fn rotate_min() -> U256 {
    eth_wei(10.0)
}

pub fn hopper_min() -> U256 {
    eth_wei(0.5)
}

pub fn hopper_max() -> U256 {
    eth_wei(2.5)
}

pub fn leftover_min() -> U256 {
    eth_wei(0.25)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ADA5_NEVER_ARM, DAFC_NEVER_ARM, DISTRIBUTOR_BASE_NEVER_ARM};

    #[test]
    fn never_arm_includes_infra_sweep_and_sibling_desks() {
        let f70d: Address = "0xf70da97812cb96acdf810712aa562db8dfa3dbef"
            .parse()
            .unwrap();
        let sweep: Address = "0x0936e77b7f2E3813AAD0399bBBB48632399cb8A6"
            .parse()
            .unwrap();
        let ur: Address = "0x8876789976dEcBfCbBbe364623C63652db8C0904"
            .parse()
            .unwrap();
        let treasury: Address = "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
            .parse()
            .unwrap();
        assert!(is_never_arm(f70d));
        assert!(is_never_arm(sweep));
        assert!(is_never_arm(ur));
        assert!(is_never_arm(DAFC_NEVER_ARM));
        assert!(is_never_arm(DISTRIBUTOR_BASE_NEVER_ARM));
        assert!(is_never_arm(ADA5_NEVER_ARM));
        let add805: Address = "0xadd805893787ce0e7d8dd40177b01e0418871e4d"
            .parse()
            .unwrap();
        assert!(is_never_arm(add805));
        let permit2_proxy: Address = "0x8eABB4E117fB70b346592e013855f6d825F50af1"
            .parse()
            .unwrap();
        assert!(is_never_arm(permit2_proxy));
        assert!(!is_never_arm(treasury));
    }

    #[test]
    fn rotate_min_is_ten_eth_exact() {
        assert_eq!(rotate_min(), U256::from(10_000_000_000_000_000_000u128));
        assert!(U256::from(9_545_400_000_000_000_000u128) < rotate_min());
        assert!(U256::from(9_999_999_999_999_999_999u128) < rotate_min());
        assert_eq!(eth_wei(10.0), rotate_min());
    }

    #[test]
    fn hopper_max_is_two_point_five_eth() {
        assert_eq!(hopper_max(), eth_wei(2.5));
        assert_eq!(hopper_min(), eth_wei(0.5));
        assert!(eth_wei(2.293) <= hopper_max());
        assert!(eth_wei(2.51) > hopper_max());
        assert!(eth_wei(1.2) <= hopper_max());
        assert!(eth_wei(0.49) < hopper_min());
    }
}
