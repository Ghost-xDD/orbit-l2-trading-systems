//! Canonical Uniswap-V2 router `0x89e5db8b…` (547dd6). `factory()` on-chain is
//! `0x8bcEaA40…` == `create2::V2_FACTORY` (checked 2026-09-08), so every adjacent
//! path pair is `v2_pair(a, b)` — CREATE2, never scanned. Fee-on-transfer variants
//! share the path ABI; the swapper's `_swapCp` measures the pair's real amount-in
//! (phase 3) so FoT sells do not revert on K.

use crate::create2::v2_pair;
use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::types::{
    is_funding_asset, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop, LeaderTrade, MinOutBasis,
    Position, Route, UnadaptedReason, VenueId, WETH,
};
use crate::venue::Venue;
use alloy::primitives::{address, Address, U256};

pub const V2_ROUTER_89E5: Address = address!("89e5db8b5aa49aa85ac63f691524311aeb649eba");

/// swapExactETHForTokensSupportingFeeOnTransferTokens(uint256,address[],address,uint256)
pub const SEL_ETH_FOR_TOKENS_FOT: [u8; 4] = [0xb6, 0xf9, 0xde, 0x95];
/// swapExactTokensForETHSupportingFeeOnTransferTokens(uint256,uint256,address[],address,uint256)
pub const SEL_TOKENS_FOR_ETH_FOT: [u8; 4] = [0x79, 0x1a, 0xc9, 0x47];
/// swapExactETHForTokens(uint256,address[],address,uint256)
pub const SEL_ETH_FOR_TOKENS: [u8; 4] = [0x7f, 0xf3, 0x6a, 0xb5];
/// swapExactTokensForETH(uint256,uint256,address[],address,uint256)
pub const SEL_TOKENS_FOR_ETH: [u8; 4] = [0x18, 0xcb, 0xaf, 0xe5];
/// swapExactTokensForTokens(uint256,uint256,address[],address,uint256)
pub const SEL_TOKENS_FOR_TOKENS: [u8; 4] = [0x38, 0xed, 0x17, 0x39];
pub const V2_SELECTORS: [[u8; 4]; 5] = [
    SEL_ETH_FOR_TOKENS_FOT,
    SEL_TOKENS_FOR_ETH_FOT,
    SEL_ETH_FOR_TOKENS,
    SEL_TOKENS_FOR_ETH,
    SEL_TOKENS_FOR_TOKENS,
];

fn word(input: &[u8], i: usize) -> Option<&[u8]> {
    input.get(4 + 32 * i..4 + 32 * (i + 1))
}
fn word_u(input: &[u8], i: usize) -> Option<U256> {
    word(input, i).map(U256::from_be_slice)
}
fn word_addr(input: &[u8], i: usize) -> Option<Address> {
    let w = word(input, i)?;
    if w[..12].iter().any(|b| *b != 0) {
        return None;
    }
    Some(Address::from_slice(&w[12..]))
}

struct Parsed {
    amount_in_calldata: Option<U256>,
    amount_out_min: U256,
    path: Vec<Address>,
}

/// Strict ABI: the `path` offset must point exactly where the static head ends.
fn parse(input: &[u8]) -> Option<Parsed> {
    let sel: [u8; 4] = input.get(..4)?.try_into().ok()?;
    let eth_in = sel == SEL_ETH_FOR_TOKENS_FOT || sel == SEL_ETH_FOR_TOKENS;
    let (amount_in_calldata, amount_out_min, off_idx, head_words) = if eth_in {
        (None, word_u(input, 0)?, 1usize, 4usize)
    } else {
        (Some(word_u(input, 0)?), word_u(input, 1)?, 2usize, 5usize)
    };
    let off = word_u(input, off_idx)?;
    if off != U256::from(32 * head_words) {
        return None;
    }
    let n = word_u(input, head_words)?;
    if n < U256::from(2) || n > U256::from(8) {
        return None;
    }
    let n = n.to::<usize>();
    if input.len() != 4 + 32 * (head_words + 1 + n) {
        return None;
    }
    let mut path = Vec::with_capacity(n);
    for i in 0..n {
        path.push(word_addr(input, head_words + 1 + i)?);
    }
    Some(Parsed {
        amount_in_calldata,
        amount_out_min,
        path,
    })
}

fn cp_hop(a: Address, b: Address) -> Hop {
    Hop {
        command_type: 0,
        token_in: a,
        token_out: b,
        fee: 0,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: v2_pair(a, b),
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    }
}

pub fn decode_v2(tx: &FeedTx) -> Result<LeaderTrade, UnadaptedReason> {
    let p = parse(&tx.input).ok_or(UnadaptedReason::UnknownOp)?;
    let first = p.path[0];
    let last = *p.path.last().unwrap();
    let (is_sell, token, amount_in) = match (
        p.amount_in_calldata,
        is_funding_asset(first),
        is_funding_asset(last),
    ) {
        // ETH in: value is the size; path[0] must be WETH
        (None, _, _) if first == WETH && !tx.value.is_zero() && !is_funding_asset(last) => {
            (false, last, tx.value)
        }
        (None, _, _) => return Err(UnadaptedReason::TokenMismatch),
        // token in
        (Some(a), true, false) => (false, last, a),
        (Some(a), false, true) => (true, first, a),
        (Some(_), _, _) => return Err(UnadaptedReason::TokenMismatch),
    };
    if p.path.windows(2).any(|w| w[0] == w[1]) {
        return Err(UnadaptedReason::TokenMismatch);
    }
    let hops: Vec<Hop> = p.path.windows(2).map(|w| cp_hop(w[0], w[1])).collect();
    Ok(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::V2Router,
        token,
        amount_in,
        amount_out_min: p.amount_out_min,
        route: Route::Uniswap(hops),
        min_out_basis: MinOutBasis::Implied,
        is_sell,
        unknown_cmd: 0,
    })
}

pub struct V2RouterVenue;

impl Venue for V2RouterVenue {
    fn id(&self) -> VenueId {
        VenueId::V2Router
    }
    fn claims(&self, to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        to == V2_ROUTER_89E5 && V2_SELECTORS.contains(&selector)
    }
    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded {
        if !self.claims(tx.to, tx.selector(), idx) {
            return Decoded::None;
        }
        match decode_v2(tx) {
            Ok(t) => Decoded::Exact(t),
            Err(_) => Decoded::None,
        }
    }
    fn decode_all(&self, tx: &FeedTx, idx: &WarmIndex) -> Vec<Decoded> {
        vec![self.decode(tx, idx)]
    }
    fn unadapted(&self, tx: &FeedTx) -> Option<UnadaptedReason> {
        if !self.claims(tx.to, tx.selector(), &WarmIndex::default()) {
            return None;
        }
        decode_v2(tx).err()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::create2::v2_pair;
    use crate::index::WarmIndex;
    use crate::types::{Decoded, EncodeCtx, ExitMode, Route, WETH};
    use alloy::primitives::{address, Bytes, B256};

    const LEADER: Address = address!("547dd6e4b0296446837d15776e1d9318ba20824f");
    const VIRTUAL: Address = address!("c6911796042b15d7fa4f6cde69e245ddcd3d9c31");
    const MEME_AF4C: Address = address!("af4c10fef50059d1e3e8ab1c80e46db6a76098b4");
    const MEME_0188: Address = address!("0188da44dcc9b6c9d0d80de904c633c5ff227777");

    fn feed(name: &str, value: u128) -> FeedTx {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        FeedTx {
            tx_hash: B256::repeat_byte(0x2f),
            from: LEADER,
            to: V2_ROUTER_89E5,
            value: U256::from(value),
            input: Bytes::from(std::fs::read(dir.join(format!("{name}.bin"))).unwrap()),
        }
    }

    #[test]
    fn claims_only_the_89e5_router_and_the_five_swap_selectors() {
        let v = V2RouterVenue;
        let idx = WarmIndex::default();
        for s in V2_SELECTORS {
            assert!(v.claims(V2_ROUTER_89E5, s, &idx));
            assert!(!v.claims(Address::repeat_byte(0x11), s, &idx));
        }
        assert!(!v.claims(V2_ROUTER_89E5, [0x18, 0x16, 0x0d, 0xdd], &idx));
    }

    #[test]
    fn buy_three_path_is_two_cp_hops_with_create2_pairs() {
        let t = match V2RouterVenue.decode(
            &feed("v2_547dd6_buy_3path_f4ee", 75_000_000_000_000_000),
            &WarmIndex::default(),
        ) {
            Decoded::Exact(t) => t,
            other => panic!("{other:?}"),
        };
        assert!(!t.is_sell);
        assert_eq!(t.token, MEME_AF4C);
        assert_eq!(t.amount_in, U256::from(75_000_000_000_000_000u128));
        assert_eq!(t.min_out_basis, MinOutBasis::Implied);
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 2);
        assert_eq!(
            (h[0].command_type, h[0].token_in, h[0].token_out, h[0].payer),
            (0, WETH, VIRTUAL, v2_pair(WETH, VIRTUAL))
        );
        assert_eq!(
            (h[1].command_type, h[1].token_in, h[1].token_out, h[1].payer),
            (0, VIRTUAL, MEME_AF4C, v2_pair(VIRTUAL, MEME_AF4C))
        );
        // receipt pairs: 0xd95e8e2c… (WETH/VIRTUAL), 0xc4ad95e1… (VIRTUAL/meme)
        assert!(
            h[0].payer.as_slice().starts_with(&[0xd9, 0x5e, 0x8e, 0x2c]),
            "{}",
            h[0].payer
        );
        assert!(
            h[1].payer.as_slice().starts_with(&[0xc4, 0xad, 0x95, 0xe1]),
            "{}",
            h[1].payer
        );
    }

    #[test]
    fn buy_two_path() {
        let Decoded::Exact(t) = V2RouterVenue.decode(
            &feed("v2_547dd6_buy_2path_9b03", 90_000_000_000_000_000),
            &WarmIndex::default(),
        ) else {
            panic!()
        };
        assert_eq!(t.token, MEME_0188);
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 1);
        assert!(
            h[0].payer.as_slice().starts_with(&[0x28, 0x84, 0xee, 0xfc]),
            "{}",
            h[0].payer
        );
    }

    #[test]
    fn sell_three_path_amount_in_from_calldata_token_is_path0() {
        let Decoded::Exact(t) =
            V2RouterVenue.decode(&feed("v2_547dd6_sell_3path_ab08", 0), &WarmIndex::default())
        else {
            panic!()
        };
        assert!(t.is_sell);
        assert_eq!(t.token, MEME_AF4C);
        assert_eq!(
            t.amount_in,
            U256::from_str_radix("f4023b016ed9ce4f7307", 16).unwrap()
        );
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 2);
        assert_eq!(h[1].token_out, WETH);
    }

    #[test]
    fn sell_two_path() {
        let Decoded::Exact(t) =
            V2RouterVenue.decode(&feed("v2_547dd6_sell_2path_cac1", 0), &WarmIndex::default())
        else {
            panic!()
        };
        assert!(t.is_sell);
        assert_eq!(t.token, MEME_0188);
    }

    #[test]
    fn buy_with_zero_value_or_non_weth_path0_is_token_mismatch() {
        let mut f = feed("v2_547dd6_buy_3path_f4ee", 0);
        assert!(matches!(
            V2RouterVenue.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(
            V2RouterVenue.unadapted(&f),
            Some(UnadaptedReason::TokenMismatch)
        );
        f.value = U256::from(1u8);
        let mut input = f.input.to_vec();
        // path[0] word is at 4 + 32*5 (amountOutMin, offset, to, deadline, len) → corrupt it
        input[4 + 32 * 5 + 12] ^= 0xff;
        f.input = Bytes::from(input);
        assert_eq!(
            V2RouterVenue.unadapted(&f),
            Some(UnadaptedReason::TokenMismatch)
        );
    }

    #[test]
    fn malformed_abi_is_unknown_op() {
        let mut f = feed("v2_547dd6_buy_3path_f4ee", 75_000_000_000_000_000);
        f.input = Bytes::from(f.input[..40].to_vec());
        assert!(matches!(
            V2RouterVenue.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(
            V2RouterVenue.unadapted(&f),
            Some(UnadaptedReason::UnknownOp)
        );
    }

    #[test]
    fn encode_buy_and_sell_round_trip() {
        let ctx = EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        };
        let Decoded::Exact(t) = V2RouterVenue.decode(
            &feed("v2_547dd6_buy_3path_f4ee", 75_000_000_000_000_000),
            &WarmIndex::default(),
        ) else {
            panic!()
        };
        let call = V2RouterVenue
            .encode_buy(&t, U256::from(10u64.pow(16)), U256::from(1), &ctx)
            .unwrap();
        assert_eq!(call.to, ctx.swapper);
        let p = crate::types::Position {
            token: t.token,
            amount: U256::from(5),
            funding_asset: WETH,
            route: t.route.clone(),
            venue: VenueId::V2Router,
            leader: LEADER,
            exit_mode: ExitMode::default(),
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
            hold_secs: 0,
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
        assert!(V2RouterVenue
            .encode_sell(&p, U256::from(5), U256::from(1), &ctx)
            .is_ok());
    }
}
