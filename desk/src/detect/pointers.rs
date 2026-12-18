use crate::detect::never_arm::{is_never_arm, rotate_min};
use crate::feed::FeedTx;
use alloy::primitives::{Address, U256};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub addr: Address,
    pub from: Address,
    pub wei: U256,
    pub at_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PointerState {
    pub treasury: Address,
    pub operator: Address,
    pub helper: Option<Address>,
    pub candidate: Option<Candidate>,
}

pub fn is_dynamic_skip(addr: Address, pointers: &PointerState) -> bool {
    if is_never_arm(addr) {
        return true;
    }
    if addr == pointers.treasury || addr == pointers.operator {
        return true;
    }
    pointers.helper.is_some_and(|helper| helper == addr)
}

pub fn observe_smash(tx: &FeedTx, pointers: &PointerState) -> Option<Candidate> {
    let from_is_pointer = tx.from == pointers.treasury
        || tx.from == pointers.operator
        || pointers
            .candidate
            .as_ref()
            .is_some_and(|c| c.addr == tx.from);
    if !from_is_pointer {
        return None;
    }
    if tx.value < rotate_min() {
        return None;
    }
    let to = tx.to?;
    if is_dynamic_skip(to, pointers) {
        return None;
    }
    Some(Candidate {
        addr: to,
        from: tx.from,
        wei: tx.value,
        at_unix: tx.timestamp.map(|t| t as i64).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::never_arm::eth_wei;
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
    fn nine_point_five_topup_is_not_a_rotate() {
        let p = seed_pointers();
        let tx = native(
            p.treasury,
            p.operator,
            U256::from(9_545_400_000_000_000_000u128),
        );
        assert!(observe_smash(&tx, &p).is_none());
    }

    #[test]
    fn thirty_four_eth_to_fresh_eoa_is_candidate() {
        let p = seed_pointers();
        let fresh = Address::from([0x11; 20]);
        let tx = native(
            p.operator,
            fresh,
            U256::from(34_444_900_000_000_000_000u128),
        );
        let c = observe_smash(&tx, &p).expect("candidate");
        assert_eq!(c.addr, fresh);
        assert_eq!(c.from, p.operator);
        assert_eq!(c.wei, U256::from(34_444_900_000_000_000_000u128));
    }

    #[test]
    fn smash_into_sweep_set_is_ignored() {
        let p = seed_pointers();
        let sweep: Address = "0x0936e77b7f2E3813AAD0399bBBB48632399cb8A6"
            .parse()
            .unwrap();
        let tx = native(p.operator, sweep, eth_wei(12.0));
        assert!(observe_smash(&tx, &p).is_none());
    }

    #[test]
    fn smash_into_f70d_is_ignored() {
        let p = seed_pointers();
        let f70d: Address = "0xf70da97812cb96acdf810712aa562db8dfa3dbef"
            .parse()
            .unwrap();
        let tx = native(p.treasury, f70d, eth_wei(12.0));
        assert!(observe_smash(&tx, &p).is_none());
    }

    #[test]
    fn smash_into_add805_is_ignored() {
        let p = seed_pointers();
        let add805: Address = "0xadd805893787ce0e7d8dd40177b01e0418871e4d"
            .parse()
            .unwrap();
        let tx = native(p.operator, add805, eth_wei(12.0));
        assert!(observe_smash(&tx, &p).is_none());
    }

    #[test]
    fn create_to_none_is_not_a_smash() {
        let p = seed_pointers();
        let mut tx = native(p.operator, Address::ZERO, eth_wei(12.0));
        tx.to = None;
        assert!(observe_smash(&tx, &p).is_none());
    }

    #[test]
    fn ten_eth_exact_to_fresh_eoa_is_candidate() {
        let p = seed_pointers();
        let fresh = Address::from([0x22; 20]);
        let tx = native(p.treasury, fresh, eth_wei(10.0));
        assert!(observe_smash(&tx, &p).is_some());
    }

    #[test]
    fn smash_does_not_promote() {
        let p = seed_pointers();
        let fresh = Address::from([0x33; 20]);
        let tx = native(p.operator, fresh, eth_wei(12.0));
        let c = observe_smash(&tx, &p).expect("candidate");
        assert_eq!(c.addr, fresh);
        assert!(p.candidate.is_none());
    }

    #[test]
    fn smash_from_current_candidate_is_a_new_candidate() {
        let mut p = seed_pointers();
        let mid = Address::from([0x51; 20]);
        let next = Address::from([0x03; 20]);
        p.candidate = Some(Candidate {
            addr: mid,
            from: p.operator,
            wei: eth_wei(44.0),
            at_unix: 0,
        });
        let tx = native(mid, next, eth_wei(44.0));
        let c = observe_smash(&tx, &p).expect("chained smash");
        assert_eq!(c.addr, next);
        assert_eq!(c.from, mid);
    }

    #[test]
    fn smash_from_unrelated_eoa_is_not_a_candidate() {
        let p = seed_pointers();
        let stranger = Address::from([0x99; 20]);
        let next = Address::from([0x03; 20]);
        let tx = native(stranger, next, eth_wei(44.0));
        assert!(observe_smash(&tx, &p).is_none());
    }
}
