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

pub fn strategy() -> Address {
    "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
        .parse()
        .unwrap()
}

pub fn launcher() -> Address {
    "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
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

#[derive(Debug, Clone, Default)]
pub struct FeedWatch {
    pub treasury: Address,
    pub operator: Address,
    pub helper: Option<Address>,
    pub candidate: Option<Address>,
    pub hoppers: HashSet<Address>,
    pub shooters: HashSet<Address>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedToAddrs {
    pub launcher: Address,
    pub strategy: Address,
    pub multicall3: Address,
    pub pons_v1: Address,
    pub pons_v2: Address,
    pub lifi: Address,
    pub relay: Address,
}

pub fn feed_match(tx: &FeedTx, watch: &FeedWatch, to_addrs: &FeedToAddrs) -> bool {
    if tx.from == watch.treasury
        || tx.from == watch.operator
        || watch.helper == Some(tx.from)
        || watch.candidate == Some(tx.from)
        || watch.hoppers.contains(&tx.from)
        || watch.shooters.contains(&tx.from)
    {
        return true;
    }
    let Some(to) = tx.to else {
        return false;
    };
    to == to_addrs.launcher
        || to == to_addrs.strategy
        || to == to_addrs.multicall3
        || to == to_addrs.pons_v1
        || to == to_addrs.pons_v2
        || to == to_addrs.lifi
        || to == to_addrs.relay
        || watch.helper == Some(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Bytes, B256, U256};

    fn empty_watch() -> FeedWatch {
        FeedWatch::default()
    }

    fn cfg_addrs() -> FeedToAddrs {
        FeedToAddrs {
            launcher: launcher(),
            strategy: strategy(),
            multicall3: "0xca11bde05977b3631167028862be2a173976ca11"
                .parse()
                .unwrap(),
            pons_v1: pons_v1_factory(),
            pons_v2: pons_v2_factory(),
            lifi: "0xb477751b76cf82d00a686a1232f5fcd772414af3"
                .parse()
                .unwrap(),
            relay: "0x4cd00e387622c35bddb9b4c962c136462338bc31"
                .parse()
                .unwrap(),
        }
    }

    fn native(from: Address, to: Address, value: U256) -> FeedTx {
        FeedTx {
            tx_hash: B256::from([0x11; 32]),
            from,
            to: Some(to),
            input: Bytes::new(),
            value,
            timestamp: None,
        }
    }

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
        let launcher = launcher();
        let strategy = strategy();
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

        let class = classify_launch(
            &tx,
            launcher,
            strategy,
            pons_v1_factory(),
            pons_v2_factory(),
        );
        assert_eq!(class, LaunchClass::Instant);
        assert!(should_buy(class));
    }

    #[test]
    fn random_contract_with_embedded_launcher_is_not_instant() {
        let launcher = launcher();
        let strategy = strategy();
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

        let class = classify_launch(
            &tx,
            launcher,
            strategy,
            pons_v1_factory(),
            pons_v2_factory(),
        );
        assert_eq!(class, LaunchClass::None);
    }

    #[test]
    fn instant_to_launcher_from_hopper_is_instant() {
        let launcher = launcher();
        let hopper: Address = "0xc92ffaa59cd5a8a7e896c827bcb38e6c58acdbf3"
            .parse()
            .unwrap();
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: hopper,
            to: Some(launcher),
            input: Bytes::from(vec![0; 4]),
            value: U256::from(132_300_447_144_484_263u128),
            timestamp: None,
        };
        assert_eq!(
            classify_launch(
                &tx,
                launcher,
                strategy(),
                pons_v1_factory(),
                pons_v2_factory()
            ),
            LaunchClass::Instant
        );
        assert!(should_buy(LaunchClass::Instant));
    }

    #[test]
    fn feed_match_does_not_subscribe_to_all_ur() {
        let ur: Address = "0x8876789976dEcBfCbBbe364623C63652db8C0904"
            .parse()
            .unwrap();
        let stranger = Address::from([0xab; 20]);
        let tx = native(stranger, ur, U256::ZERO);
        assert!(!feed_match(&tx, &empty_watch(), &cfg_addrs()));
    }

    #[test]
    fn feed_match_sees_launcher_to_and_hopper_from() {
        let hopper = Address::from([0xc9; 20]);
        let mut watch = empty_watch();
        watch.hoppers.insert(hopper);
        let to_launcher = native(Address::from([0xab; 20]), launcher(), U256::ZERO);
        assert!(feed_match(&to_launcher, &empty_watch(), &cfg_addrs()));
        let from_hopper = native(hopper, ur_addr(), U256::ZERO);
        assert!(feed_match(&from_hopper, &watch, &cfg_addrs()));
    }

    fn ur_addr() -> Address {
        "0x8876789976dEcBfCbBbe364623C63652db8C0904"
            .parse()
            .unwrap()
    }
}
