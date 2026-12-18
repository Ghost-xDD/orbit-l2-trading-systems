use crate::detect::hotset::HotSet;
use crate::detect::never_arm::{hopper_max, hopper_min, leftover_min};
use crate::detect::pointers::{is_dynamic_skip, PointerState};
use crate::feed::FeedTx;
use alloy::primitives::Address;

fn from_is_funder(tx_from: Address, pointers: &PointerState) -> bool {
    tx_from == pointers.treasury
        || tx_from == pointers.operator
        || pointers
            .candidate
            .as_ref()
            .is_some_and(|c| c.addr == tx_from)
}

pub fn observe_native_hopper(tx: &FeedTx, pointers: &PointerState) -> Option<Address> {
    if !from_is_funder(tx.from, pointers) {
        return None;
    }
    if tx.value < hopper_min() || tx.value > hopper_max() {
        return None;
    }
    let to = tx.to?;
    if is_dynamic_skip(to, pointers) {
        return None;
    }
    Some(to)
}

pub fn native_hopper_promotes_candidate(tx: &FeedTx, pointers: &PointerState) -> bool {
    observe_native_hopper(tx, pointers).is_some()
        && pointers
            .candidate
            .as_ref()
            .is_some_and(|c| c.addr == tx.from)
}

pub fn observe_leftover_hopper(
    tx: &FeedTx,
    hot: &HotSet,
    pointers: &PointerState,
    now_unix: i64,
    ttl_secs: u64,
) -> Option<Address> {
    if !hot.is_hot(tx.from, now_unix, ttl_secs) {
        return None;
    }
    if tx.value < leftover_min() {
        return None;
    }
    let to = tx.to?;
    if is_dynamic_skip(to, pointers) {
        return None;
    }
    Some(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::never_arm::eth_wei;
    use crate::detect::observe_smash;
    use crate::detect::pointers::Candidate;
    use crate::feed::FeedTx;
    use crate::types::HopperSource;
    use alloy::primitives::{Address, Bytes, B256, U256};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn seed_pointers() -> PointerState {
        PointerState {
            treasury: "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
                .parse()
                .unwrap(),
            operator: "0x62A89722B96991a8cE3cF98d877aBbCcc24208E7"
                .parse()
                .unwrap(),
            helper: Some(
                "0xAC166bAf1c8b6370bcfC236778F5796B72cb7968"
                    .parse()
                    .unwrap(),
            ),
            candidate: None,
        }
    }

    fn native(from: Address, to: Address, value: U256) -> FeedTx {
        static N: AtomicU64 = AtomicU64::new(1);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let mut hash = [0u8; 32];
        hash[24..].copy_from_slice(&n.to_be_bytes());
        FeedTx {
            tx_hash: B256::from(hash),
            from,
            to: Some(to),
            input: Bytes::new(),
            value,
            timestamp: None,
        }
    }

    #[test]
    fn de9e_style_0_778_arms_native_hopper() {
        let p = PointerState {
            treasury: Address::from([1; 20]),
            operator: Address::from([2; 20]),
            helper: None,
            candidate: None,
        };
        let hopper = Address::from([0x40; 20]);
        let tx = native(p.operator, hopper, U256::from(778_000_000_000_000_000u128));
        assert_eq!(observe_native_hopper(&tx, &p), Some(hopper));
    }

    #[test]
    fn operator_drip_to_current_operator_is_not_a_hopper() {
        let p = seed_pointers();
        let tx = native(p.treasury, p.operator, eth_wei(0.9));
        assert!(observe_native_hopper(&tx, &p).is_none());
    }

    #[test]
    fn leftover_e220_to_c92f_arms_next_hopper() {
        let p = seed_pointers();
        let e220: Address = "0xe2201b8bcc7d4888b01a5df3f2583a9f41641577"
            .parse()
            .unwrap();
        let c92f: Address = "0xc92ffaa59cd5a8a7e896c827bcb38e6c58acdbf3"
            .parse()
            .unwrap();
        let mut hot = HotSet::new();
        hot.upsert(e220, HopperSource::Relay, 1_000);
        let tx = native(e220, c92f, U256::from(1_194_351_475_141_750_687u128));
        assert_eq!(
            observe_leftover_hopper(&tx, &hot, &p, 1_000, 12 * 3600),
            Some(c92f)
        );
    }

    #[test]
    fn leftover_to_treasury_does_not_arm_and_does_not_rotate() {
        let p = seed_pointers();
        let hopper = Address::from([0xee; 20]);
        let mut hot = HotSet::new();
        hot.upsert(hopper, HopperSource::Native, 0);
        let tx = native(hopper, p.treasury, eth_wei(1.0));
        assert!(observe_leftover_hopper(&tx, &hot, &p, 0, 12 * 3600).is_none());
        assert!(observe_smash(&tx, &p).is_none());
    }

    #[test]
    fn leftover_one_eth_to_add805_does_not_arm() {
        let p = seed_pointers();
        let hopper = Address::from([0xee; 20]);
        let add805: Address = "0xadd805893787ce0e7d8dd40177b01e0418871e4d"
            .parse()
            .unwrap();
        let mut hot = HotSet::new();
        hot.upsert(hopper, HopperSource::Native, 0);
        let tx = native(hopper, add805, eth_wei(1.0));
        assert!(observe_leftover_hopper(&tx, &hot, &p, 0, 12 * 3600).is_none());
    }

    #[test]
    fn sweep_1_1_eth_from_operator_is_not_a_hopper() {
        let p = seed_pointers();
        let sweep: Address = "0x0936e77b7f2E3813AAD0399bBBB48632399cb8A6"
            .parse()
            .unwrap();
        let tx = native(p.operator, sweep, U256::from(1_105_704_000_000_000_000u128));
        assert!(observe_native_hopper(&tx, &p).is_none());
    }

    #[test]
    fn smash_candidate_0_778_arms_hopper_and_flags_promote() {
        let mut p = seed_pointers();
        let cand = Address::from([0xca; 20]);
        p.candidate = Some(Candidate {
            addr: cand,
            from: p.treasury,
            wei: eth_wei(12.0),
            at_unix: 0,
        });
        let hopper = Address::from([0x40; 20]);
        let tx = native(cand, hopper, U256::from(778_000_000_000_000_000u128));
        assert_eq!(observe_native_hopper(&tx, &p), Some(hopper));
        assert!(native_hopper_promotes_candidate(&tx, &p));
    }

    #[test]
    fn last_five_native_sizes_arm() {
        let p = seed_pointers();
        let hopper = Address::from([0x40; 20]);
        for eth in [1.2, 1.345, 1.763, 2.018, 2.293] {
            let tx = native(p.operator, hopper, eth_wei(eth));
            assert_eq!(
                observe_native_hopper(&tx, &p),
                Some(hopper),
                "native {eth} ETH must arm"
            );
        }
    }

    #[test]
    fn native_below_min_or_above_max_does_not_arm() {
        let p = seed_pointers();
        let hopper = Address::from([0x40; 20]);
        assert!(observe_native_hopper(&native(p.operator, hopper, eth_wei(0.49)), &p).is_none());
        assert!(observe_native_hopper(&native(p.operator, hopper, eth_wei(2.51)), &p).is_none());
        assert!(observe_native_hopper(&native(p.operator, hopper, eth_wei(7.6)), &p).is_none());
    }
}
