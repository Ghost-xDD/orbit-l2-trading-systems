pub mod abi;
pub mod error;
pub mod factory;
pub mod send_lock;
pub mod transfer;
pub mod v4;

use alloy::primitives::B256;

pub use error::{ExecAttempt, ExecError};
pub use send_lock::ExecSendLock;
pub use transfer::transfer_native_eth;

pub struct ExecFill {
    pub tokens: f64,
    pub eth: f64,
    pub tx_hash: B256,
    pub price: f64,
    pub attempt: Option<ExecAttempt>,
}
