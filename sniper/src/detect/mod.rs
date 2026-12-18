mod dedup;
mod desk;
mod drip;
mod instant;

pub use dedup::AttemptDedup;
pub use desk::{canonical_hubs, ecb429, never_arm, spinner, treasury_7e35, working_cap};
pub use drip::{classify_drip, classify_hopper_out, wei_to_eth, DripDecision, HopperOut};
pub use instant::{
    decode_initialize_log, looks_like_instant, resolve_instant_launch, InstantLaunch, PoolKey,
    INITIALIZE_TOPIC0,
};

use alloy::primitives::Address;

pub fn addr(s: &str) -> Address {
    s.parse().expect("static address")
}
