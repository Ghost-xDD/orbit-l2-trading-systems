use crate::index::WarmIndex;
use crate::venue::Venue;
use alloy::primitives::{address, Address};

/// Route sources are checked in venue slice order — call sites pass GMGN then E492 then Pons
/// so router `to`+selector wins over curve index when both could match.
pub fn classify<'a>(
    to: Address,
    selector: [u8; 4],
    idx: &WarmIndex,
    venues: &'a [&'a dyn Venue],
) -> Option<&'a dyn Venue> {
    venues.iter().copied().find(|v| v.claims(to, selector, idx))
}

pub fn is_static_known(to: Address) -> bool {
    matches!(
        to,
        t if t == address!("0000ffffbe8efe702c8703ae3477ff5de3d319c0")
            || t == address!("23f8209572b4a1c2ad88a42749e830791fb027f1")
            || t == address!("8366a39CC670B4001A1121B8F6A443A643e40951")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::WarmIndex;
    use crate::types::{Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, LeaderTrade, VenueId};
    use crate::venue::Venue;
    use alloy::primitives::{address, Address, U256};

    const GMGN: Address = address!("65050a9b7e5075a2ba5ced7b1b64ee66262c40dc");
    const PONS_LAB: Address = address!("e33E9E479dF8802cb0866d5d05258bEc4cF62948");
    const INSTANT_LAUNCHER: Address = address!("0000ffffbe8efe702c8703ae3477ff5de3d319c0");
    const BUY: [u8; 4] = [0x59, 0xa8, 0x7b, 0xc1];
    const SELL: [u8; 4] = [0xd0, 0x4c, 0x69, 0x83];
    const LAB: [u8; 4] = [0xf8, 0x5f, 0x8e, 0x41];
    const SWAP: [u8; 4] = [0x4d, 0x81, 0x9a, 0x2a];

    struct StubGmgn;

    impl Venue for StubGmgn {
        fn id(&self) -> VenueId {
            VenueId::Gmgn
        }

        fn claims(&self, to: Address, selector: [u8; 4], _: &WarmIndex) -> bool {
            to == GMGN && selector == SWAP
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
    }

    struct StubPons;

    impl Venue for StubPons {
        fn id(&self) -> VenueId {
            VenueId::Pons
        }

        fn claims(&self, to: Address, selector: [u8; 4], idx: &WarmIndex) -> bool {
            (to == PONS_LAB && selector == LAB)
                || (idx.is_pons_curve(to) && (selector == BUY || selector == SELL))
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
            Err(EncodeSkip::NotDirect)
        }
    }

    fn venues() -> [&'static dyn Venue; 4] {
        static GMGN_STUB: StubGmgn = StubGmgn;
        static E492: crate::e492::E492Venue = crate::e492::E492Venue;
        static PONS_STUB: StubPons = StubPons;
        static UR: crate::ur::UrVenue = crate::ur::UrVenue;
        [&GMGN_STUB, &E492, &PONS_STUB, &UR]
    }

    #[test]
    fn gmgn_swap_claims_gmgn_not_pons() {
        let idx = WarmIndex::default();
        let v = venues();
        let hit = classify(GMGN, SWAP, &idx, &v).unwrap();
        assert_eq!(hit.id(), VenueId::Gmgn);
    }

    #[test]
    fn e492_swap_claims_e492_not_gmgn() {
        let idx = WarmIndex::default();
        let v = venues();
        let hit = classify(crate::e492::E492_ROUTER, SWAP, &idx, &v).unwrap();
        assert_eq!(hit.id(), VenueId::E492);
    }

    #[test]
    fn same_selector_on_gmgn_to_is_still_gmgn() {
        let idx = WarmIndex::default();
        let v = venues();
        let hit = classify(GMGN, SWAP, &idx, &v).unwrap();
        assert_eq!(hit.id(), VenueId::Gmgn);
    }

    #[test]
    fn selector_swap_on_unknown_proxy_is_none() {
        let idx = WarmIndex::default();
        let v = venues();
        assert!(classify(Address::repeat_byte(0xee), SWAP, &idx, &v).is_none());
    }

    #[test]
    fn selector_swap_on_instant_launcher_is_not_e492() {
        let idx = WarmIndex::default();
        let v = venues();
        assert!(classify(INSTANT_LAUNCHER, SWAP, &idx, &v).is_none());
    }

    #[test]
    fn pons_launch_and_buy_claims_pons() {
        let idx = WarmIndex::default();
        let v = venues();
        assert_eq!(
            classify(PONS_LAB, LAB, &idx, &v).unwrap().id(),
            VenueId::Pons
        );
    }

    #[test]
    fn selector_buy_on_instant_launcher_is_not_pons() {
        let idx = WarmIndex::default();
        let v = venues();
        assert!(classify(INSTANT_LAUNCHER, BUY, &idx, &v).is_none());
    }

    #[test]
    fn curve_buy_claims_pons_only_when_indexed() {
        let mut idx = WarmIndex::default();
        let curve = Address::repeat_byte(0x42);
        let v = venues();
        assert!(classify(curve, BUY, &idx, &v).is_none());
        idx.insert_pons_curve(curve, Address::repeat_byte(0x43));
        assert_eq!(classify(curve, BUY, &idx, &v).unwrap().id(), VenueId::Pons);
    }

    #[test]
    fn unknown_to_is_none() {
        let idx = WarmIndex::default();
        let v = venues();
        assert!(classify(Address::repeat_byte(0x11), SWAP, &idx, &v).is_none());
    }
}
