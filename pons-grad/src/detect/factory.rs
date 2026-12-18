use crate::feed::FeedTx;
use alloy::primitives::{address, Address};

pub const PONS_V2_LAUNCH: [u8; 4] = [0xf3, 0x5a, 0xbb, 0xcf];
pub const PONS_V2_LAUNCH_EXEMPTIONS: [u8; 4] = [0xa7, 0x21, 0x01, 0xaf];
pub const PONS_V2_LAUNCH_FOR: [u8; 4] = [0xd6, 0xa0, 0xee, 0xf5];
pub const PONS_V2_LAUNCH_AND_BUY: [u8; 4] = [0xf8, 0x5f, 0x8e, 0x41];
pub const PONS_V2_GRADUATE: [u8; 4] = [0xff, 0x6d, 0x8d, 0x05];
pub const PONS_V2_CREATE_POOL: [u8; 4] = [0x2f, 0x53, 0xef, 0x2f];
pub const PONS_V2_LAUNCH_AND_BUY_ADDR: Address =
    address!("e33e9e479df8802cb0866d5d05258bec4cf62948");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactoryOp {
    Launch,
    Graduate,
    CreatePool,
    Other,
}

pub fn factory_to(tx: &FeedTx, factory: Address) -> bool {
    tx.to == Some(factory)
}

pub fn classify_factory(tx: &FeedTx, factory: Address) -> FactoryOp {
    let input = tx.input.as_ref();
    if input.len() < 4 {
        return FactoryOp::Other;
    }

    if tx.to == Some(PONS_V2_LAUNCH_AND_BUY_ADDR) {
        return if input[0..4] == PONS_V2_LAUNCH_AND_BUY {
            FactoryOp::Launch
        } else {
            FactoryOp::Other
        };
    }

    if !factory_to(tx, factory) {
        return FactoryOp::Other;
    }

    if crate::detect::create2::is_launch_selector(input) {
        FactoryOp::Launch
    } else if input[0..4] == PONS_V2_GRADUATE {
        FactoryOp::Graduate
    } else if input[0..4] == PONS_V2_CREATE_POOL {
        FactoryOp::CreatePool
    } else {
        FactoryOp::Other
    }
}

pub fn token_from_address_call(input: &[u8]) -> Option<Address> {
    if input.len() < 36 {
        return None;
    }
    Address::try_from(&input[16..36]).ok()
}

pub fn is_eth_pair(pair: Address) -> bool {
    pair.is_zero()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::FeedTx;
    use alloy::primitives::{Address, Bytes, B256, U256};

    fn factory() -> Address {
        "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e"
            .parse()
            .unwrap()
    }

    fn feed_tx(to: Address, input: Bytes) -> FeedTx {
        FeedTx {
            tx_hash: B256::ZERO,
            from: Address::from([1; 20]),
            to: Some(to),
            input,
            value: U256::ZERO,
            timestamp: None,
        }
    }

    fn address_call_input(selector: [u8; 4], token: Address) -> Bytes {
        let mut input = selector.to_vec();
        input.extend_from_slice(&[0u8; 12]);
        input.extend_from_slice(token.as_slice());
        Bytes::from(input)
    }

    #[test]
    fn launch_token_to_factory_is_launch_not_buy() {
        let factory_addr = factory();
        let tx = feed_tx(factory_addr, Bytes::from(PONS_V2_LAUNCH.to_vec()));
        let op = classify_factory(&tx, factory_addr);
        assert_eq!(op, FactoryOp::Launch);
        assert!(!matches!(op, FactoryOp::CreatePool));
    }

    #[test]
    fn launch_and_buy_helper_is_launch_not_other() {
        let helper: Address = "0xe33E9E479dF8802cb0866d5d05258bEc4cF62948"
            .parse()
            .unwrap();
        let tx = feed_tx(helper, Bytes::from([0xf8, 0x5f, 0x8e, 0x41].to_vec()));
        assert_eq!(classify_factory(&tx, factory()), FactoryOp::Launch);
    }

    #[test]
    fn launch_token_exemption_and_forwarder_overloads_are_launch() {
        let factory_addr = factory();
        let exempt = feed_tx(
            factory_addr,
            Bytes::from(PONS_V2_LAUNCH_EXEMPTIONS.to_vec()),
        );
        let forward = feed_tx(factory_addr, Bytes::from(PONS_V2_LAUNCH_FOR.to_vec()));
        assert_eq!(classify_factory(&exempt, factory_addr), FactoryOp::Launch);
        assert_eq!(classify_factory(&forward, factory_addr), FactoryOp::Launch);
    }

    #[test]
    fn create_graduated_pool_extracts_token_from_calldata() {
        let token: Address = "0x1234567890123456789012345678901234567890"
            .parse()
            .unwrap();
        let input = address_call_input(PONS_V2_CREATE_POOL, token);
        assert_eq!(token_from_address_call(input.as_ref()), Some(token));

        let factory_addr = factory();
        let tx = feed_tx(factory_addr, input);
        assert_eq!(classify_factory(&tx, factory_addr), FactoryOp::CreatePool);
    }

    #[test]
    fn graduate_to_factory_is_graduate_not_buy() {
        let factory_addr = factory();
        let tx = feed_tx(factory_addr, Bytes::from(PONS_V2_GRADUATE.to_vec()));
        let op = classify_factory(&tx, factory_addr);
        assert_eq!(op, FactoryOp::Graduate);
        assert!(!matches!(op, FactoryOp::CreatePool));
    }

    #[test]
    fn non_zero_pair_token_is_not_eth_pair() {
        let pair: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        assert!(!is_eth_pair(pair));
    }

    #[test]
    fn zero_address_is_eth_pair() {
        assert!(is_eth_pair(Address::ZERO));
    }

    #[test]
    fn weth_is_not_eth_pair() {
        let weth: Address = "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
            .parse()
            .unwrap();
        assert!(!is_eth_pair(weth));
    }

    #[test]
    fn factory_to_matches_factory_recipient() {
        let factory_addr = factory();
        let tx = feed_tx(factory_addr, Bytes::from(PONS_V2_LAUNCH.to_vec()));
        assert!(factory_to(&tx, factory_addr));
    }

    #[test]
    fn factory_to_rejects_other_recipient() {
        let factory_addr = factory();
        let other: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let tx = feed_tx(other, Bytes::from(PONS_V2_LAUNCH.to_vec()));
        assert!(!factory_to(&tx, factory_addr));
    }
}
