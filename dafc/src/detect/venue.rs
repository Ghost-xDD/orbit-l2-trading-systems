use crate::detect::instant::looks_like_instant;
use crate::feed::FeedTx;
use alloy::primitives::Address;
use std::collections::HashSet;

pub const PONS_V2_LAUNCH: [u8; 4] = [0xf3, 0x5a, 0xbb, 0xcf];

pub fn pons_v1_factory() -> Address {
    "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
        .parse()
        .unwrap()
}

pub fn pons_v2_factory() -> Address {
    "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e"
        .parse()
        .unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchClass {
    Instant,
    PonsV1,
    PonsV2,
    None,
}

pub fn classify_launch(
    tx: &FeedTx,
    launcher: Address,
    strategy: Address,
    v1: Address,
    v2: Address,
) -> LaunchClass {
    if tx.to == Some(v2) {
        let input = tx.input.as_ref();
        if input.len() >= 4 && input[0..4] == PONS_V2_LAUNCH {
            return LaunchClass::PonsV2;
        }
    }
    if tx.to == Some(v1) {
        return LaunchClass::PonsV1;
    }
    if looks_like_instant(tx, launcher, strategy) {
        return LaunchClass::Instant;
    }
    LaunchClass::None
}

pub fn should_buy(class: LaunchClass) -> bool {
    matches!(class, LaunchClass::Instant | LaunchClass::PonsV1)
}

pub fn feed_match(
    tx: &FeedTx,
    dafc: Address,
    v1: Address,
    v2: Address,
    hot: &HashSet<Address>,
) -> bool {
    tx.to == Some(dafc) || tx.to == Some(v1) || tx.to == Some(v2) || hot.contains(&tx.from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::rail::dafc_addr;
    use alloy::primitives::{Bytes, B256, U256};

    #[test]
    fn v2_launch_token_is_watch_only() {
        let v2 = pons_v2_factory();
        let mut input = PONS_V2_LAUNCH.to_vec();
        input.extend_from_slice(&[0u8; 64]);
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::from([1; 20]),
            to: Some(v2),
            input: Bytes::from(input),
            value: U256::from(500_000_000_000_000u64),
            timestamp: None,
        };
        assert_eq!(
            classify_launch(&tx, Address::ZERO, Address::ZERO, pons_v1_factory(), v2),
            LaunchClass::PonsV2
        );
        assert!(!should_buy(LaunchClass::PonsV2));
    }

    #[test]
    fn v1_factory_to_is_pons_v1_and_buyable() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::from([2; 20]),
            to: Some(pons_v1_factory()),
            input: Bytes::from(vec![0, 0, 0, 0]),
            value: U256::ZERO,
            timestamp: None,
        };
        assert_eq!(
            classify_launch(
                &tx,
                Address::ZERO,
                Address::ZERO,
                pons_v1_factory(),
                pons_v2_factory()
            ),
            LaunchClass::PonsV1
        );
        assert!(should_buy(LaunchClass::PonsV1));
    }

    #[test]
    fn multicall3_wrapped_instant_launch_is_buyable() {
        let multicall3: Address = "0xca11bde05977b3631167028862be2a173976ca11"
            .parse()
            .unwrap();
        let launcher: Address = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
            .parse()
            .unwrap();
        let strategy: Address = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
            .parse()
            .unwrap();
        let mut input = vec![0xde, 0xad, 0xbe, 0xef];
        input.extend_from_slice(&[0u8; 12]);
        input.extend_from_slice(launcher.as_slice());
        let tx = FeedTx {
            tx_hash: B256::from([8; 32]),
            from: Address::from([8; 20]),
            to: Some(multicall3),
            input: Bytes::from(input),
            value: U256::ZERO,
            timestamp: None,
        };

        let class = classify_launch(&tx, launcher, strategy, pons_v1_factory(), pons_v2_factory());
        assert_eq!(class, LaunchClass::Instant);
        assert!(should_buy(class));
    }

    #[test]
    fn random_contract_with_embedded_launcher_is_not_instant() {
        let launcher: Address = "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
            .parse()
            .unwrap();
        let strategy: Address = "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
            .parse()
            .unwrap();
        let other: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let mut input = vec![0xde, 0xad, 0xbe, 0xef];
        input.extend_from_slice(&[0u8; 12]);
        input.extend_from_slice(launcher.as_slice());
        let tx = FeedTx {
            tx_hash: B256::from([9; 32]),
            from: Address::from([9; 20]),
            to: Some(other),
            input: Bytes::from(input),
            value: U256::ZERO,
            timestamp: None,
        };

        let class = classify_launch(&tx, launcher, strategy, pons_v1_factory(), pons_v2_factory());
        assert_eq!(class, LaunchClass::None);
    }

    #[test]
    fn feed_match_sees_dafc_even_when_hot_set_empty() {
        let dafc = dafc_addr();
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::from([3; 20]),
            to: Some(dafc),
            input: Bytes::from(vec![]),
            value: U256::ZERO,
            timestamp: None,
        };
        assert!(feed_match(
            &tx,
            dafc,
            pons_v1_factory(),
            pons_v2_factory(),
            &HashSet::new()
        ));
    }
}
