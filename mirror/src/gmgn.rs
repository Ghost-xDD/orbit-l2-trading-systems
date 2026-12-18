use crate::create2::v3_pool;
use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::tape::scan_unaligned_addresses;
use crate::types::{
    phase2_execute, pinned_meme, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop, LeaderTrade,
    MinOutBasis, Position, Route, VenueId, WETH,
};
use crate::venue::Venue;
use alloy::primitives::{address, Address, U256};
use alloy::sol;
use alloy::sol_types::SolCall;

pub const GMGN_ROUTER: Address = address!("65050a9b7e5075a2ba5ced7b1b64ee66262c40dc");
pub const GMGN_SWAP: [u8; 4] = [0x4d, 0x81, 0x9a, 0x2a];

/// GMGN's own opcode for a direct Pons bonding-curve swap. Distinct from the
/// MirrorSwapper `kind` enum in `encode::map_hop` — see `hop_from_command` below,
/// which is where the translation happens.
const GMGN_CT_PONS_CURVE: u8 = 27;

/// GMGN's own opcode for a V3 swap whose `payer` we do not trust (unlike ct 1/12,
/// which pass `payer` straight through to `map_hop`'s kind-1 arm). See
/// `hop_from_command` below.
const GMGN_CT_V3_UNVERIFIED_PAYER: u8 = 5;

/// Same normalisation x39 applies to curve hops (`x39::as_native`): `_swapCurve`
/// requires `curve.pairToken() == quote`, and Pons native-quoted curves have
/// `pairToken() == address(0)`, never WETH. GMGN already emits `address(0)` for the
/// native side of every ct-27 hop we've seen (3650/3650 on the committed tapes), but
/// this keeps the two decoders' curve handling identical and fails safe if that ever
/// changes upstream.
fn as_native(a: Address) -> Address {
    if a == WETH {
        Address::ZERO
    } else {
        a
    }
}

/// Translate one decoded `SwapCommand` into the `Hop` `encode::map_hop` understands.
/// GMGN ct 27 (Pons curve, direct) is decode-only today: `map_hop` has no arm for
/// commandType 27, so it always resolves to `Skip(NotEncodable)` even though the
/// deployed swapper's kind-3 path (`_swapCurve`) can fire it. Remap it to the
/// swapper's own kind-3 hop shape here — same shape x39's `curve_hop` builds — so
/// `map_hop` and `fireable_command_type` treat it exactly like any other curve hop,
/// gated on `MIRROR_SWAPPER_PONS_CURVE` same as everywhere else. Every other
/// commandType passes through unchanged.
fn hop_from_command(command: &SwapCommand) -> Hop {
    if command.commandType == GMGN_CT_PONS_CURVE {
        let token_in = as_native(command.currency0);
        let token_out = as_native(command.currency1);
        return Hop {
            command_type: 3,
            token_in,
            token_out,
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: phase2_execute(3),
        };
    }
    // ct 5 is GMGN's other V3 opcode; on the committed tapes every ct-5 `payer`
    // already equals `v3_pool(currency0, currency1, fee)` (42/42, all `fee=10000`,
    // `tickSpacing` always 0 — `_swapV3` never reads it, only `map_hop`'s fee/tick
    // conversion does). Unlike ct 1/12, we do not pass GMGN's `payer` through: we
    // derive the pool address ourselves the same way x39's `v3_hop_on` does, so a
    // ct-5 hop can never point at an address GMGN's calldata merely claims is a
    // pool. ct 13 looks like V3 (fee/tick present) but its `payer` matches no known
    // factory (0/10 on the tapes) — likely an Algebra-style pool; left unmapped, so
    // it stays `Skip(NotEncodable)` rather than firing at an unverified address.
    if command.commandType == GMGN_CT_V3_UNVERIFIED_PAYER {
        let fee = command.fee.to::<u32>();
        return Hop {
            command_type: 1,
            token_in: command.currency0,
            token_out: command.currency1,
            fee,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: v3_pool(command.currency0, command.currency1, fee),
            pool_manager: Address::ZERO,
            execute_in_phase2: phase2_execute(1),
        };
    }
    Hop {
        command_type: command.commandType,
        token_in: command.currency0,
        token_out: command.currency1,
        fee: command.fee.to::<u32>(),
        tick_spacing: command.tickSpacing.as_i32(),
        hooks: command.hooks,
        payer: command.payer,
        pool_manager: command.poolManager,
        execute_in_phase2: phase2_execute(command.commandType),
    }
}

sol! {
    /// One hop in the leader router's `swap` calldata. Layout matches the
    /// canonical ABI tuple behind selector `0x4d819a2a`.
    struct SwapCommand {
        uint8 commandType;
        address currency0;
        address currency1;
        address payer;
        uint24 fee;
        int24 tickSpacing;
        address hooks;
        bytes hookData;
        address poolManager;
        bytes32 salt;
    }

    function swap(
        SwapCommand[] commands,
        address recipient,
        uint256 amountIn,
        uint256 amountOutMin,
        uint256 deadline
    ) external payable;
}

pub fn decode_swap_call(input: &[u8]) -> Option<swapCall> {
    swapCall::abi_decode(input, true).ok()
}

/// Exact GMGN-router buy of a token. Lane B router-early abort.
pub fn router_buy_token(tx: &FeedTx, idx: &WarmIndex) -> Option<Address> {
    if tx.to != GMGN_ROUTER {
        return None;
    }
    match GmgnVenue.decode(tx, idx) {
        Decoded::Exact(t) if !t.is_sell => Some(t.token),
        _ => None,
    }
}

pub fn hops_from_swap(call: &swapCall) -> Vec<Hop> {
    call.commands.iter().map(hop_from_command).collect()
}

pub struct GmgnVenue;

impl Venue for GmgnVenue {
    fn id(&self) -> VenueId {
        VenueId::Gmgn
    }

    fn claims(&self, to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        to == GMGN_ROUTER && selector == GMGN_SWAP
    }

    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded {
        if !self.claims(tx.to, tx.selector(), idx) {
            return Decoded::None;
        }

        let Some(call) = decode_swap_call(&tx.input) else {
            return partial_from_scan(tx, idx);
        };
        let hops = hops_from_swap(&call);
        let is_sell = tx.value.is_zero();
        let token = pinned_meme(&hops, is_sell);
        if token.is_zero() {
            return Decoded::None;
        }

        Decoded::Exact(LeaderTrade {
            tx_hash: tx.tx_hash,
            leader: tx.from,
            venue: VenueId::Gmgn,
            token,
            amount_in: call.amountIn,
            amount_out_min: call.amountOutMin,
            route: Route::Uniswap(hops),
            min_out_basis: if call.amountOutMin.is_zero() {
                MinOutBasis::AbsoluteFloor
            } else {
                MinOutBasis::Implied
            },
            is_sell: tx.value.is_zero(),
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
        venue: VenueId::Gmgn,
        token,
        amount_in: tx.value,
        amount_out_min: U256::ZERO,
        route: Route::Uniswap(Vec::new()),
        min_out_basis: MinOutBasis::AbsoluteFloor,
        is_sell: tx.value.is_zero(),
        unknown_cmd: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{EncodeCtx, MinOutBasis, Route, VenueId};
    use alloy::primitives::{address, Bytes, B256};

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    fn command(
        command_type: u8,
        token_in: Address,
        token_out: Address,
        fee: u32,
        tick_spacing: i32,
    ) -> SwapCommand {
        SwapCommand {
            commandType: command_type,
            currency0: token_in,
            currency1: token_out,
            payer: Address::repeat_byte(command_type.wrapping_add(1)),
            fee: fee.try_into().unwrap(),
            tickSpacing: tick_spacing.try_into().unwrap(),
            hooks: Address::repeat_byte(command_type.wrapping_add(2)),
            hookData: Default::default(),
            poolManager: Address::repeat_byte(command_type.wrapping_add(3)),
            salt: Default::default(),
        }
    }

    fn swap_input(commands: Vec<SwapCommand>, amount_out_min: U256) -> Bytes {
        Bytes::from(
            swapCall {
                commands,
                recipient: Address::repeat_byte(0x77),
                amountIn: U256::from(1_000_000_000_000_000_000u64),
                amountOutMin: amount_out_min,
                deadline: U256::from(u64::MAX),
            }
            .abi_encode(),
        )
    }

    fn decode_exact(tx: FeedTx) -> crate::types::LeaderTrade {
        let Decoded::Exact(trade) = GmgnVenue.decode(&tx, &WarmIndex::default()) else {
            panic!("expected exact decode");
        };
        trade
    }

    #[test]
    fn selector_matches_sol_binding() {
        assert_eq!(swapCall::SELECTOR, GMGN_SWAP);
    }

    #[test]
    fn decode_swap_call_reads_yoda_fixture() {
        let input = include_bytes!("../testdata/gmgn_yoda.bin");
        let call = decode_swap_call(input).expect("yoda abi");
        let hops = hops_from_swap(&call);
        assert_eq!(hops.len(), 1);
        assert_eq!(call.amountIn, U256::from(250_000_000_000_000_000u64));
    }

    #[test]
    fn yoda_decodes_every_hop_not_just_the_first() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::repeat_byte(0x11),
            to: GMGN_ROUTER,
            value: U256::from(250_000_000_000_000_000u64),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/gmgn_yoda.bin")),
        };

        let trade = decode_exact(tx);
        assert!(!trade.is_sell);
        let Route::Uniswap(hops) = trade.route else {
            panic!("expected uniswap route");
        };
        assert!(!hops.is_empty());
        assert_eq!(hops.len(), 1);
        assert_eq!(trade.token, hops.last().unwrap().token_out);
    }

    #[test]
    fn weth_spy_token_two_hop_is_exact_and_phase2_on_1_and_2() {
        let weth = address!("c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2");
        let spy = address!("1111111111111111111111111111111111111111");
        let token = address!("2222222222222222222222222222222222222222");
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x01),
            from: Address::repeat_byte(0x12),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: swap_input(
                vec![
                    command(1, weth, spy, 2500, 60),
                    command(2, spy, token, 3000, 120),
                ],
                U256::from(123),
            ),
        };

        let trade = decode_exact(tx);
        assert!(!trade.is_sell);
        assert_eq!(trade.min_out_basis, MinOutBasis::Implied);
        assert_eq!(trade.token, token);
        let Route::Uniswap(hops) = trade.route else {
            panic!("expected uniswap route");
        };
        assert_eq!(hops.len(), 2);
        assert!(hops[0].execute_in_phase2);
        assert!(hops[1].execute_in_phase2);
        assert_eq!(hops[0].token_in, weth);
        assert_eq!(hops[0].token_out, spy);
        assert_eq!(hops[1].token_in, spy);
        assert_eq!(hops[1].token_out, token);
    }

    #[test]
    fn value_zero_is_a_sell_even_with_the_same_selector() {
        let meme = address!("3333333333333333333333333333333333333333");
        let weth = address!("0Bd7D308f8E1639FAb988df18A8011f41EAcAD73");
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x02),
            from: Address::repeat_byte(0x13),
            to: GMGN_ROUTER,
            value: U256::ZERO,
            input: swap_input(vec![command(2, meme, weth, 3000, 60)], U256::from(456)),
        };

        let trade = decode_exact(tx);
        assert!(trade.is_sell);
        assert!(matches!(trade.route, Route::Uniswap(_)));
    }

    #[test]
    fn gmgn_sell_pins_hop0_meme_not_last_token_out() {
        let meme = address!("3333333333333333333333333333333333333333");
        let weth = address!("0Bd7D308f8E1639FAb988df18A8011f41EAcAD73");
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x22),
            from: Address::repeat_byte(0x13),
            to: GMGN_ROUTER,
            value: U256::ZERO,
            input: swap_input(vec![command(2, meme, weth, 3000, 60)], U256::from(1)),
        };
        let trade = decode_exact(tx);
        assert!(trade.is_sell);
        assert_eq!(trade.token, meme);
        assert_ne!(trade.token, weth);
    }

    #[test]
    fn command_type_0_is_phase2_command_type_4_is_decode_only() {
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x03),
            from: Address::repeat_byte(0x14),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: swap_input(
                vec![
                    command(
                        0,
                        Address::ZERO,
                        address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                        2500,
                        60,
                    ),
                    command(
                        1,
                        address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                        address!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
                        2500,
                        60,
                    ),
                    command(
                        2,
                        address!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
                        address!("cccccccccccccccccccccccccccccccccccccccc"),
                        2500,
                        60,
                    ),
                    command(
                        4,
                        address!("cccccccccccccccccccccccccccccccccccccccc"),
                        address!("dddddddddddddddddddddddddddddddddddddddd"),
                        2500,
                        60,
                    ),
                    command(
                        27,
                        address!("dddddddddddddddddddddddddddddddddddddddd"),
                        address!("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"),
                        2500,
                        60,
                    ),
                ],
                U256::ZERO,
            ),
        };

        let trade = decode_exact(tx);
        assert_eq!(trade.min_out_basis, MinOutBasis::AbsoluteFloor);
        let Route::Uniswap(hops) = trade.route else {
            panic!("expected uniswap route");
        };
        assert_eq!(hops.len(), 5);
        assert!(hops[0].execute_in_phase2);
        assert!(hops[1].execute_in_phase2);
        assert!(hops[2].execute_in_phase2);
        assert!(!hops[3].execute_in_phase2);
        // ct 27 (Pons curve, direct) is remapped to the swapper's kind-3 shape by
        // `hop_from_command`, so it's phase2-eligible only when the swapper has kind 3
        // (`MIRROR_SWAPPER_PONS_CURVE`). Caps are off by default in tests, so it stays
        // decode-only here; see `ct27_is_remapped_to_kind3_and_native_normalised` for
        // the caps-on case.
        assert_eq!(hops[4].command_type, 3);
        assert!(!hops[4].execute_in_phase2);
    }

    #[test]
    fn ct27_is_remapped_to_kind3_and_native_normalised() {
        let weth = WETH;
        let meme = address!("2222222222222222222222222222222222222222");
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x09),
            from: Address::repeat_byte(0x20),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: swap_input(vec![command(27, weth, meme, 0, 0)], U256::ZERO),
        };
        let trade = decode_exact(tx);
        let Route::Uniswap(hops) = trade.route else {
            panic!("expected uniswap route");
        };
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].command_type, 3);
        // as_native: the WETH side of a curve hop is rewritten to address(0), same as
        // x39's `as_native`. GMGN's real ct-27 hops already carry address(0) directly
        // (verified against the committed tapes), but this keeps both decoders' curve
        // handling identical if that ever changes upstream.
        assert!(hops[0].token_in.is_zero());
        assert_eq!(hops[0].token_out, meme);
        // Without caps, kind 3 is unfireable everywhere (encode.rs), so decode-only.
        assert!(!hops[0].execute_in_phase2);
        assert!(!crate::encode::caps().pons_curve);

        crate::encode::with_caps(
            crate::encode::SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                let tx = FeedTx {
                    tx_hash: B256::repeat_byte(0x0b),
                    from: Address::repeat_byte(0x20),
                    to: GMGN_ROUTER,
                    value: U256::from(1),
                    input: swap_input(vec![command(27, weth, meme, 0, 0)], U256::ZERO),
                };
                let trade = decode_exact(tx);
                let Route::Uniswap(hops) = trade.route else {
                    panic!("expected uniswap route");
                };
                assert_eq!(hops.len(), 1);
                assert_eq!(hops[0].command_type, 3);
                assert!(hops[0].execute_in_phase2);
            },
        );
    }

    #[test]
    fn ct5_is_remapped_to_kind1_with_derived_pool_not_gmgn_payer() {
        let weth = WETH;
        let meme = address!("2222222222222222222222222222222222222222");
        // GMGN's payer for this hop is a real address on the tapes; we must ignore
        // it and derive our own, so make it obviously wrong here to prove that.
        let spoofed_payer = Address::repeat_byte(0xee);
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x0c),
            from: Address::repeat_byte(0x21),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: swap_input(vec![command(5, weth, meme, 10_000, 0)], U256::ZERO),
        };
        let trade = decode_exact(tx);
        let Route::Uniswap(hops) = trade.route else {
            panic!("expected uniswap route");
        };
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].command_type, 1);
        assert_eq!(hops[0].token_in, weth);
        assert_eq!(hops[0].token_out, meme);
        assert_eq!(hops[0].fee, 10_000);
        assert_eq!(hops[0].payer, crate::create2::v3_pool(weth, meme, 10_000));
        assert_ne!(
            hops[0].payer, spoofed_payer,
            "sanity: helper builds a real address"
        );
        // No caps needed — kind 1 is unconditionally fireable.
        assert!(hops[0].execute_in_phase2);
    }

    #[test]
    fn ct5_derived_pool_matches_a_real_gmgn_hop_on_the_committed_tapes() {
        // 0xc9d91597…d928f / 0xee68c2a2…82ac2 pair from a real ct-5 hop on the
        // committed tapes (WETH -> meme, fee 10000): GMGN's own `payer` for that
        // hop already equals what we derive here.
        let weth = WETH;
        let meme = address!("c9d915979684cddd9ab4d0980f914edd6d8d928f");
        let real_gmgn_payer = address!("ee68c2a28834d653f6f5e64473893fb8f5a82ac2");
        assert_eq!(crate::create2::v3_pool(weth, meme, 10_000), real_gmgn_payer);
    }

    #[test]
    fn currency_fields_are_token_in_token_out() {
        let virtual_token = address!("ffffffffffffffffffffffffffffffffffffffff");
        let mocha = address!("0101010101010101010101010101010101010101");
        assert!(virtual_token > mocha);
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x04),
            from: Address::repeat_byte(0x15),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: swap_input(
                vec![command(0, virtual_token, mocha, 1234, -77)],
                U256::ZERO,
            ),
        };

        let trade = decode_exact(tx);
        let Route::Uniswap(hops) = trade.route else {
            panic!("expected uniswap route");
        };
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].token_in, virtual_token);
        assert_eq!(hops[0].token_out, mocha);
        assert_eq!(trade.token, mocha);
    }

    #[test]
    fn claims_only_router_and_swap_selector() {
        let g = GmgnVenue;
        let idx = WarmIndex::default();
        assert!(g.claims(GMGN_ROUTER, GMGN_SWAP, &idx));
        assert!(!g.claims(GMGN_ROUTER, [0, 0, 0, 0], &idx));
        assert!(!g.claims(Address::repeat_byte(0xaa), GMGN_SWAP, &idx));
    }

    #[test]
    fn abi_fail_empty_index_is_none() {
        let mut input = GMGN_SWAP.to_vec();
        input.extend_from_slice(&[0u8; 60]);
        let token = Address::repeat_byte(0x43);
        input[5..25].copy_from_slice(token.as_slice());
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x06),
            from: Address::repeat_byte(0x17),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: Bytes::from(input),
        };
        assert!(matches!(
            GmgnVenue.decode(&tx, &WarmIndex::default()),
            Decoded::None
        ));
    }

    #[test]
    fn gmgn_partial_sell_has_zero_amount_in() {
        let mut idx = WarmIndex::default();
        let token = Address::repeat_byte(0x43);
        idx.insert_pons_curve(Address::repeat_byte(0x42), token);
        let mut input = GMGN_SWAP.to_vec();
        input.extend_from_slice(token.as_slice());
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x0a),
            from: Address::repeat_byte(0x21),
            to: GMGN_ROUTER,
            value: U256::ZERO,
            input: Bytes::from(input),
        };
        let Decoded::Partial(trade) = GmgnVenue.decode(&tx, &idx) else {
            panic!("expected partial decode");
        };
        assert!(trade.is_sell);
        assert_eq!(trade.amount_in, U256::ZERO);
        assert_eq!(trade.amount_in, tx.value);
    }

    #[test]
    fn abi_fail_known_token_unaligned_is_partial() {
        let mut idx = WarmIndex::default();
        let token = Address::repeat_byte(0x43);
        idx.insert_pons_curve(Address::repeat_byte(0x42), token);
        let mut input = GMGN_SWAP.to_vec();
        input.extend_from_slice(&[0u8; 60]);
        input[5..25].copy_from_slice(token.as_slice());
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x07),
            from: Address::repeat_byte(0x18),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: Bytes::from(input),
        };
        let Decoded::Partial(trade) = GmgnVenue.decode(&tx, &idx) else {
            panic!("expected partial decode");
        };
        assert_eq!(trade.token, token);
        assert_eq!(trade.min_out_basis, MinOutBasis::AbsoluteFloor);
        assert_eq!(trade.amount_in, U256::from(1));
    }

    #[test]
    fn abi_fail_unknown_window_is_none() {
        let mut idx = WarmIndex::default();
        idx.insert_pons_curve(Address::repeat_byte(0x42), Address::repeat_byte(0x43));
        let mut input = GMGN_SWAP.to_vec();
        input.extend_from_slice(&[0u8; 60]);
        input[5..25].copy_from_slice(Address::repeat_byte(0x99).as_slice());
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x08),
            from: Address::repeat_byte(0x19),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: Bytes::from(input),
        };
        assert!(matches!(GmgnVenue.decode(&tx, &idx), Decoded::None));
    }

    #[test]
    fn yoda_encode_buy_is_execute_not_gmgn_router() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::repeat_byte(0x11),
            to: GMGN_ROUTER,
            value: U256::from(250_000_000_000_000_000u64),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/gmgn_yoda.bin")),
        };
        let t = decode_exact(tx);
        let call = GmgnVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .unwrap();
        assert_ne!(call.to, GMGN_ROUTER);
        assert_eq!(call.to, ctx().swapper);
    }

    #[test]
    fn yoda_encode_sell_matches_encode_uniswap_sell() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::repeat_byte(0x11),
            to: GMGN_ROUTER,
            value: U256::from(250_000_000_000_000_000u64),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/gmgn_yoda.bin")),
        };
        let t = decode_exact(tx);
        let Route::Uniswap(hops) = &t.route else {
            panic!("uniswap");
        };
        let p = crate::types::Position {
            token: t.token,
            amount: U256::from(1),
            funding_asset: hops[0].token_in,
            route: t.route.clone(),
            venue: VenueId::Gmgn,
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
        let a = GmgnVenue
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
    fn encode_buy_no_longer_panics_phase_2() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::repeat_byte(0x11),
            to: GMGN_ROUTER,
            value: U256::from(250_000_000_000_000_000u64),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/gmgn_yoda.bin")),
        };
        let t = decode_exact(tx);
        let call = GmgnVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .unwrap();
        assert_eq!(call.to, ctx().swapper);
    }

    #[test]
    fn observe_records_nothing_required_this_phase() {
        let mut idx = WarmIndex::default();
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x05),
            from: Address::repeat_byte(0x16),
            to: GMGN_ROUTER,
            value: U256::from(1),
            input: swap_input(
                vec![command(
                    0,
                    Address::ZERO,
                    address!("abababababababababababababababababababab"),
                    0,
                    0,
                )],
                U256::ZERO,
            ),
        };

        GmgnVenue.observe(&tx, &mut idx);
        assert!(idx.token_for_curve(Address::repeat_byte(0xff)).is_none());
    }
}
