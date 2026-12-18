use alloy::primitives::{Address, Bytes, B256, U256};

pub mod decode;
pub mod r#loop;

pub use decode::{decode_l2_transactions, parse_feed_frame};
pub use r#loop::run_feed_forever;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedTx {
    pub tx_hash: B256,
    pub from: Address,
    pub to: Option<Address>,
    pub input: Bytes,
    pub value: U256,
    pub timestamp: Option<u64>,
}
