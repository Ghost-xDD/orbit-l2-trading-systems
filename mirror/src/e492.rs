use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::gmgn::{decode_swap_call, hops_from_swap, GMGN_SWAP};
use crate::index::WarmIndex;
use crate::tape::scan_unaligned_addresses;
use crate::types::{
    is_funding_asset, pinned_meme, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, LeaderTrade,
    MinOutBasis, Position, Route, VenueId,
};
use crate::venue::Venue;
use alloy::primitives::{address, Address, U256};

pub const E492_ROUTER: Address = address!("e492912F37C2A4eCa45D42DC67548F4C6Cd7ce2B");
pub use crate::types::{USDG, WETH};

pub fn is_quote_asset(addr: Address) -> bool {
    is_funding_asset(addr)
}

pub struct E492Venue;

impl Venue for E492Venue {
    fn id(&self) -> VenueId {
        VenueId::E492
    }

    fn claims(&self, to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        to == E492_ROUTER && selector == GMGN_SWAP
    }

    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded {
        if !self.claims(tx.to, tx.selector(), idx) {
            return Decoded::None;
        }
        let Some(call) = decode_swap_call(&tx.input) else {
            return partial_from_scan(tx, idx);
        };
        let hops = hops_from_swap(&call);
        let is_sell = hops
            .first()
            .map(|h| !is_quote_asset(h.token_in))
            .unwrap_or(true);
        let token = pinned_meme(&hops, is_sell);
        if token.is_zero() {
            return Decoded::None;
        }
        Decoded::Exact(LeaderTrade {
            tx_hash: tx.tx_hash,
            leader: tx.from,
            venue: VenueId::E492,
            token,
            amount_in: call.amountIn,
            amount_out_min: call.amountOutMin,
            route: Route::Uniswap(hops),
            min_out_basis: if call.amountOutMin.is_zero() {
                MinOutBasis::AbsoluteFloor
            } else {
                MinOutBasis::Implied
            },
            is_sell,
            unknown_cmd: 0,
        })
    }

    fn observe(&self, _tx: &FeedTx, _idx: &mut WarmIndex) {}

    fn encode_buy(
        &self,
        t: &LeaderTrade,
        size: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        encode_uniswap_buy(t, size, min_out, ctx)
    }

    fn encode_sell(
        &self,
        p: &Position,
        amount: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        encode_uniswap_sell(p, amount, min_out, ctx)
    }
}

fn partial_from_scan(tx: &FeedTx, idx: &WarmIndex) -> Decoded {
    let token = scan_unaligned_addresses(&tx.input)
        .into_iter()
        .find(|addr| idx.knows_token(*addr));
    let Some(token) = token else {
        return Decoded::None;
    };
    Decoded::Partial(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::E492,
        token,
        amount_in: tx.value,
        amount_out_min: U256::ZERO,
        route: Route::Uniswap(Vec::new()),
        min_out_basis: MinOutBasis::AbsoluteFloor,
        is_sell: false,
        unknown_cmd: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::executeCall;
    use crate::gmgn::GMGN_SWAP;
    use crate::index::WarmIndex;
    use crate::types::{Decoded, EncodeCtx, FeedTx, MinOutBasis, Route, VenueId};
    use crate::venue::Venue;
    use alloy::primitives::{address, Address, Bytes, B256, U256};
    use alloy::sol_types::SolCall;

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    fn trade_from_bin(bin: &[u8], value: U256) -> LeaderTrade {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: address!("2a16E2aAA49774d4446b1B5732872CF932396b00"),
            to: E492_ROUTER,
            value,
            input: Bytes::copy_from_slice(bin),
        };
        match E492Venue.decode(&tx, &WarmIndex::default()) {
            Decoded::Exact(t) => t,
            _ => panic!("exact"),
        }
    }

    #[test]
    fn x17z_fixture_is_exact_buy_two_hops_phase2() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: address!("2a16E2aAA49774d4446b1B5732872CF932396b00"),
            to: E492_ROUTER,
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_x17z.bin")),
        };
        let Decoded::Exact(trade) = E492Venue.decode(&tx, &WarmIndex::default()) else {
            panic!("expected exact");
        };
        assert_eq!(trade.venue, VenueId::E492);
        assert!(!trade.is_sell);
        assert_eq!(trade.amount_in, U256::from(100_000_000u64));
        assert_eq!(trade.min_out_basis, MinOutBasis::Implied);
        let Route::Uniswap(hops) = trade.route else {
            panic!("uniswap")
        };
        assert_eq!(hops.len(), 2);
        assert_eq!(hops[0].command_type, 1);
        assert_eq!(hops[1].command_type, 2);
        assert!(hops[0].execute_in_phase2 && hops[1].execute_in_phase2);
        assert_eq!(hops[0].token_in, USDG);
        assert_eq!(hops[0].token_out, WETH);
        assert_eq!(hops[1].token_in, Address::ZERO);
        assert_eq!(
            hops[1].token_out,
            address!("f1C66C8d49744067333dBf2Ca2ad01aa92b12777")
        );
        assert!(hops[1].pool_manager.is_zero());
        assert_eq!(trade.token, hops[1].token_out);
    }

    #[test]
    fn elon_and_pair_are_exact_buys_value_zero() {
        let elon = address!("38c4d77938821037D3A42C7Da0519ee5A9158cAD");
        let pair = address!("6b1d42927B1a84eC28Fa88d4fC6FA7AF404966be");
        let tsla = address!("322F0929c4625eD5bAd873c95208D54E1c003b2d");
        let spy = address!("117cc2133c37B721F49dE2A7a74833232B3B4C0C");
        for (bin, last, mid) in [
            (
                include_bytes!("../testdata/e492_elon.bin").as_slice(),
                elon,
                tsla,
            ),
            (
                include_bytes!("../testdata/e492_pair.bin").as_slice(),
                pair,
                spy,
            ),
        ] {
            let tx = FeedTx {
                tx_hash: B256::ZERO,
                from: address!("2a16E2aAA49774d4446b1B5732872CF932396b00"),
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(bin),
            };
            let Decoded::Exact(trade) = E492Venue.decode(&tx, &WarmIndex::default()) else {
                panic!("expected exact");
            };
            assert!(!trade.is_sell);
            assert_eq!(trade.venue, VenueId::E492);
            let Route::Uniswap(hops) = trade.route else {
                panic!("uniswap")
            };
            assert_eq!(hops.len(), 2);
            assert_eq!(hops[0].command_type, 2);
            assert_eq!(hops[1].command_type, 2);
            assert_eq!(hops[0].token_in, USDG);
            assert_eq!(hops[0].token_out, mid);
            assert_eq!(hops[1].token_in, mid);
            assert_eq!(hops[1].token_out, last);
            assert_eq!(trade.token, last);
            assert!(hops.iter().all(|h| h.pool_manager.is_zero()));
            assert!(hops.iter().all(|h| h.execute_in_phase2));
        }
    }

    #[test]
    fn gmgn_to_does_not_claim_e492() {
        let idx = WarmIndex::default();
        assert!(!E492Venue.claims(crate::gmgn::GMGN_ROUTER, GMGN_SWAP, &idx));
        assert!(E492Venue.claims(E492_ROUTER, GMGN_SWAP, &idx));
        assert!(!E492Venue.claims(E492_ROUTER, [0x09, 0x5e, 0xa7, 0xb3], &idx));
        assert!(!E492Venue.claims(Address::repeat_byte(0xee), GMGN_SWAP, &idx));
    }

    #[test]
    fn hop0_meme_to_usdg_is_sell() {
        use crate::gmgn::{swapCall, SwapCommand};
        use alloy::sol_types::SolCall;
        let meme = address!("1111111111111111111111111111111111111111");
        let command = SwapCommand {
            commandType: 2,
            currency0: meme,
            currency1: USDG,
            payer: Address::ZERO,
            fee: 3000.try_into().unwrap(),
            tickSpacing: 60.try_into().unwrap(),
            hooks: Address::ZERO,
            hookData: Default::default(),
            poolManager: Address::ZERO,
            salt: Default::default(),
        };
        let input = Bytes::from(
            swapCall {
                commands: vec![command],
                recipient: Address::ZERO,
                amountIn: U256::from(1),
                amountOutMin: U256::from(1),
                deadline: U256::from(1),
            }
            .abi_encode(),
        );
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x02),
            from: Address::repeat_byte(0x13),
            to: E492_ROUTER,
            value: U256::ZERO,
            input,
        };
        let Decoded::Exact(trade) = E492Venue.decode(&tx, &WarmIndex::default()) else {
            panic!("expected exact");
        };
        assert!(trade.is_sell);
        assert_eq!(trade.token, meme);
        assert_ne!(trade.token, USDG);
    }

    #[test]
    fn elon_encode_buy_matches_encode_uniswap_buy() {
        let t = trade_from_bin(include_bytes!("../testdata/e492_elon.bin"), U256::ZERO);
        let ctx = EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        };
        let a = E492Venue
            .encode_buy(&t, U256::from(50_000_000u64), U256::from(9), &ctx)
            .unwrap();
        let b =
            crate::encode::encode_uniswap_buy(&t, U256::from(50_000_000u64), U256::from(9), &ctx)
                .unwrap();
        assert_eq!(a.to, b.to);
        assert_eq!(a.value, b.value);
        assert_eq!(a.calldata, b.calldata);
    }

    #[test]
    fn elon_encode_sell_matches_encode_uniswap_sell() {
        let t = trade_from_bin(include_bytes!("../testdata/e492_elon.bin"), U256::ZERO);
        let p = crate::types::Position {
            token: t.token,
            amount: U256::from(1),
            funding_asset: USDG,
            route: t.route.clone(),
            venue: VenueId::E492,
            leader: t.leader,
            exit_mode: crate::types::ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        let a = E492Venue
            .encode_sell(&p, U256::from(9), U256::from(1), &ctx())
            .unwrap();
        let b =
            crate::encode::encode_uniswap_sell(&p, U256::from(9), U256::from(1), &ctx()).unwrap();
        assert_eq!(a.to, b.to);
        assert_eq!(a.value, b.value);
        assert_eq!(a.calldata, b.calldata);
        assert_eq!(a.to, ctx().swapper);
        assert!(a.value.is_zero());
    }

    #[test]
    fn weth_fixture_encodes_and_hop0_is_weth() {
        let t = trade_from_bin(
            include_bytes!("../testdata/e492_weth.bin"),
            U256::from(50_000_000_000_000_000u64),
        );
        assert_eq!(t.venue, VenueId::E492);
        assert!(!t.is_sell);
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops[0].token_in, WETH);
        assert!(hops
            .iter()
            .all(|h| h.command_type == 1 || h.command_type == 2));
        let call = E492Venue
            .encode_buy(
                &t,
                U256::from(50_000_000_000_000_000u64),
                U256::from(1),
                &ctx(),
            )
            .unwrap();
        assert!(call.value.is_zero());
    }

    #[test]
    fn ct12_fixture_is_exact_buy_two_hops() {
        let t = trade_from_bin(include_bytes!("../testdata/e492_ct12.bin"), U256::ZERO);
        assert_eq!(t.venue, VenueId::E492);
        assert!(!t.is_sell);
        assert_eq!(t.amount_in, U256::from(100_000_000u64));
        let Route::Uniswap(hops) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(hops.len(), 2);
        assert_eq!(hops[0].command_type, 12);
        assert_eq!(hops[1].command_type, 2);
        assert_eq!(hops[0].token_in, USDG);
        assert_eq!(
            hops[0].token_out,
            address!("aF3D76f1834A1d425780943C99Ea8A608f8a93f9")
        );
        assert_eq!(
            hops[0].payer,
            address!("19D55ABa3E5d2C389B7011c634725136dFDcaE33")
        );
        assert_eq!(
            hops[1].token_out,
            address!("85747822cef10Bd5aC453d35aa6A4f21D8571E18")
        );
        assert_eq!(t.token, hops[1].token_out);
        assert!(hops.iter().all(|h| h.execute_in_phase2));
        let call = E492Venue
            .encode_buy(&t, U256::from(20_000_000u64), U256::from(1), &ctx())
            .unwrap();
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.hops[0].kind, 1);
        assert_eq!(decoded.hops[0].pool, hops[0].payer);
        assert_eq!(decoded.hops[1].kind, 2);
        assert!(call.value.is_zero());
    }

    #[test]
    fn cp_fixture_encodes_kind_zero_on_live_hops() {
        let t = trade_from_bin(include_bytes!("../testdata/e492_cp.bin"), U256::ZERO);
        assert!(!t.is_sell);
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops.len(), 3);
        assert_eq!(hops[0].command_type, 1);
        assert_eq!(hops[1].command_type, 0);
        assert_eq!(hops[2].command_type, 0);
        let call = E492Venue
            .encode_buy(&t, U256::from(200_000_000u64), U256::from(1), &ctx())
            .unwrap();
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.hops[0].kind, 1);
        assert_eq!(decoded.hops[1].kind, 0);
        assert_eq!(decoded.hops[2].kind, 0);
        assert_eq!(decoded.hops[1].pool, hops[1].payer);
        assert_eq!(decoded.hops[2].pool, hops[2].payer);
    }

    #[test]
    fn e492_partial_is_never_a_sell() {
        let mut idx = WarmIndex::default();
        let token = Address::repeat_byte(0x43);
        idx.insert_pons_curve(Address::repeat_byte(0x42), token);
        let mut input = GMGN_SWAP.to_vec();
        input.extend_from_slice(token.as_slice());
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x09),
            from: Address::repeat_byte(0x20),
            to: E492_ROUTER,
            value: U256::ZERO,
            input: Bytes::from(input),
        };
        let decoded = E492Venue.decode(&tx, &idx);
        assert!(!matches!(decoded, Decoded::Exact(_)));
        let Decoded::Partial(trade) = decoded else {
            panic!("expected partial decode");
        };
        assert!(!trade.is_sell);
        assert_eq!(trade.token, token);
    }

    #[test]
    fn encode_buy_no_longer_panics_phase_2() {
        use crate::types::{Hop, LeaderTrade, Route};
        let dummy = LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0x02),
            venue: VenueId::E492,
            token: Address::repeat_byte(0x03),
            amount_in: U256::from(1),
            amount_out_min: U256::ZERO,
            route: Route::Uniswap(vec![Hop {
                command_type: 2,
                token_in: USDG,
                token_out: Address::repeat_byte(0x03),
                fee: 0,
                tick_spacing: 0,
                hooks: Address::ZERO,
                payer: Address::ZERO,
                pool_manager: Address::ZERO,
                execute_in_phase2: true,
            }]),
            min_out_basis: MinOutBasis::None,
            is_sell: false,
            unknown_cmd: 0,
        };
        let call = E492Venue
            .encode_buy(&dummy, U256::from(1), U256::ZERO, &ctx())
            .unwrap();
        assert_eq!(call.to, ctx().swapper);
    }
}
