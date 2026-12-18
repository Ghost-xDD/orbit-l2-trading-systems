use alloy::primitives::{keccak256, Address, B256, I256, U256};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchSnapshot {
    pub token: Address,
    pub curve: Address,
    pub pair_token: Address,
    pub pool_fee: u32,
    pub tick_spacing: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolKey {
    pub currency0: Address,
    pub currency1: Address,
    pub fee: u32,
    pub tick_spacing: i32,
    pub hooks: Address,
}

impl PoolKey {
    pub fn derive_pool_id(&self) -> Option<B256> {
        let mut buf = Vec::with_capacity(32 * 5);
        buf.extend_from_slice(self.currency0.into_word().as_slice());
        buf.extend_from_slice(self.currency1.into_word().as_slice());
        buf.extend_from_slice(&U256::from(self.fee).to_be_bytes::<32>());
        let tick_word = I256::try_from(self.tick_spacing).ok()?;
        buf.extend_from_slice(&tick_word.to_be_bytes::<32>());
        buf.extend_from_slice(self.hooks.into_word().as_slice());
        Some(keccak256(buf))
    }
}

pub fn sort(token: Address, pair: Address) -> (Address, Address) {
    if token < pair {
        (token, pair)
    } else {
        (pair, token)
    }
}

pub fn predicted_pool_key(snap: LaunchSnapshot, hooks: Address) -> PoolKey {
    let (currency0, currency1) = sort(snap.token, snap.pair_token);
    PoolKey {
        currency0,
        currency1,
        fee: snap.pool_fee,
        tick_spacing: snap.tick_spacing,
        hooks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meme_hook() -> Address {
        "0xe5e702641ea86f4ae6cc3cdaed2b886f976be044"
            .parse()
            .unwrap()
    }

    fn token() -> Address {
        "0x1234567890123456789012345678901234567890"
            .parse()
            .unwrap()
    }

    fn eth_snapshot() -> LaunchSnapshot {
        LaunchSnapshot {
            token: token(),
            curve: "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .unwrap(),
            pair_token: Address::ZERO,
            pool_fee: 0,
            tick_spacing: 60,
        }
    }

    #[test]
    fn eth_pair_sorts_zero_as_currency0() {
        let (c0, c1) = sort(token(), Address::ZERO);
        assert_eq!(c0, Address::ZERO);
        assert_eq!(c1, token());
    }

    #[test]
    fn eth_pair_predicted_pool_key_uses_snapshot_fee_and_tick() {
        let snap = eth_snapshot();
        let key = predicted_pool_key(snap, meme_hook());

        assert_eq!(key.currency0, Address::ZERO);
        assert_eq!(key.currency1, token());
        assert_eq!(key.fee, 0);
        assert_eq!(key.tick_spacing, 60);
        assert_eq!(key.hooks, meme_hook());
    }

    #[test]
    fn non_zero_pair_still_sorts_currencies() {
        let pair: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let (c0, c1) = sort(token(), pair);
        assert_eq!(c0, pair);
        assert_eq!(c1, token());

        let snap = LaunchSnapshot {
            token: token(),
            curve: "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                .parse()
                .unwrap(),
            pair_token: pair,
            pool_fee: 0,
            tick_spacing: 60,
        };
        let key = predicted_pool_key(snap, meme_hook());
        assert_eq!(key.currency0, pair);
        assert_eq!(key.currency1, token());
        assert_eq!(key.fee, 0);
        assert_eq!(key.tick_spacing, 60);
        assert_eq!(key.hooks, meme_hook());
    }
}
