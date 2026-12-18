use alloy::primitives::{Address, B256};
use alloy::rpc::types::Log;

pub const TOKEN_LAUNCHED_V1: B256 =
    alloy::primitives::b256!("1461370115e1c2be79cb529f8cfcbd11316e789d9c6099fc83417b0b4c48c62a");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PonsV1Launch {
    pub token: Address,
    pub creator: Address,
    pub launch_block: u64,
}

pub fn decode_pons_v1_token_launched(log: &Log) -> Option<PonsV1Launch> {
    let topics = log.topics();
    if topics.len() < 3 || topics[0] != TOKEN_LAUNCHED_V1 {
        return None;
    }
    let token = Address::from_word(topics[1]);
    let creator = Address::from_word(topics[2]);
    let launch_block = log.block_number?;
    Some(PonsV1Launch {
        token,
        creator,
        launch_block,
    })
}

pub fn pons_v1_buy_allowed(launch_block: u64, head_block: u64) -> bool {
    head_block > launch_block
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Bytes, LogData};

    #[test]
    fn pons_v1_buy_not_on_launch_block() {
        assert!(!pons_v1_buy_allowed(100, 100));
        assert!(pons_v1_buy_allowed(100, 101));
    }

    #[test]
    fn token_launched_topic2_is_creator() {
        let token = Address::from([0xaa; 20]);
        let creator = Address::from([0xbb; 20]);
        let log = Log {
            inner: alloy::primitives::Log {
                address: Address::ZERO,
                data: LogData::new_unchecked(
                    vec![TOKEN_LAUNCHED_V1, token.into_word(), creator.into_word()],
                    Bytes::from(vec![]),
                ),
            },
            block_number: Some(42),
            ..Default::default()
        };
        let launch = decode_pons_v1_token_launched(&log).expect("decode");
        assert_eq!(launch.token, token);
        assert_eq!(launch.creator, creator);
        assert_eq!(launch.launch_block, 42);
        assert_ne!(launch.creator, launch.token);
    }
}
