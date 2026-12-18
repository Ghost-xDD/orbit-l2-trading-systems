use crate::index::WarmIndex;
use crate::types::{
    Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, LeaderTrade, Position, UnadaptedReason, VenueId,
};
use alloy::primitives::{Address, U256};

pub trait Venue {
    fn id(&self) -> VenueId;
    fn claims(&self, to: Address, selector: [u8; 4], idx: &WarmIndex) -> bool;
    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded;
    /// Every trade in one tx, in calldata order. One tx can carry several
    /// independent swaps (UR). Default: the single `decode`.
    fn decode_all(&self, tx: &FeedTx, idx: &WarmIndex) -> Vec<Decoded> {
        vec![self.decode(tx, idx)]
    }
    /// Why this venue claims `tx` but returned `Decoded::None`. Consulted only in
    /// that case. `Some` → `Skip(KnownUnadapted)` with the reason on the tape row.
    fn unadapted(&self, _tx: &FeedTx) -> Option<UnadaptedReason> {
        None
    }
    fn observe(&self, tx: &FeedTx, idx: &mut WarmIndex);
    fn encode_buy(
        &self,
        t: &LeaderTrade,
        size: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip>;
    fn encode_sell(
        &self,
        _p: &Position,
        _amount: U256,
        _min_out: U256,
        _ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        unimplemented!("Phase 2")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MinOutBasis, Route};
    use alloy::primitives::{Address, B256, U256};

    struct Stub;

    impl Venue for Stub {
        fn id(&self) -> VenueId {
            VenueId::Gmgn
        }

        fn claims(&self, _: Address, _: [u8; 4], _: &WarmIndex) -> bool {
            false
        }

        fn decode(&self, _: &FeedTx, _: &WarmIndex) -> Decoded {
            Decoded::None
        }

        fn observe(&self, _: &FeedTx, _: &mut WarmIndex) {}

        fn encode_buy(
            &self,
            _t: &LeaderTrade,
            _size: U256,
            _min_out: U256,
            _ctx: &EncodeCtx,
        ) -> Result<Call, EncodeSkip> {
            Err(EncodeSkip::NotUniswap)
        }

        fn encode_sell(
            &self,
            _p: &Position,
            _amount: U256,
            _min_out: U256,
            _ctx: &EncodeCtx,
        ) -> Result<Call, EncodeSkip> {
            Err(EncodeSkip::NotUniswap)
        }
    }

    fn dummy_trade() -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0x02),
            venue: VenueId::Gmgn,
            token: Address::repeat_byte(0x03),
            amount_in: U256::from(100),
            amount_out_min: U256::ZERO,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0xde, 0xad, 0xbe, 0xef],
            },
            min_out_basis: MinOutBasis::None,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    #[test]
    fn encode_buy_no_longer_panics_phase_2() {
        let t = dummy_trade();
        let ctx = EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        };
        assert!(Stub
            .encode_buy(&t, U256::from(1), U256::ZERO, &ctx)
            .is_err());
    }
}
