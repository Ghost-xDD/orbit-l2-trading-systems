//! Misc arms, each pinned by `debug_traceTransaction` on 2026-09-08 (plan "Phase 2 —
//! Evidence"). One Exact arm (the 80c9 steps router, pools CREATE2 on the main V3
//! factory exactly as the router itself resolves them via `getPool`); every other
//! arm is claimed so the census attributes it and returns a reason. No scan, no
//! invented pool, no fire on a reasoned row.

use crate::create2::{v3_pool, V3_FACTORY};
use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::types::{
    is_funding_asset, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop, LeaderTrade, MinOutBasis,
    Position, Route, UnadaptedReason, VenueId, WETH,
};
use crate::venue::Venue;
use alloy::primitives::{address, Address, U256};

// ---- 80c9 steps router (Exact) -------------------------------------------------
pub const STEPS_ROUTER_9F0B: Address = address!("9f0be81f2d46e685177f17d4f7583e04ab492b04");
pub const STEPS_ROUTER_C3B6: Address = address!("c3b66d2c097db6b55612f4e905b63d93cd4fd3ab");
pub const SEL_STEPS: [u8; 4] = [0x54, 0x92, 0x99, 0xb8];
const STEP_WORDS: usize = 7;
const STEP_VENUE_V3: u8 = 1;

// ---- reasoned arms ---------------------------------------------------------------
pub const FCD6_LAUNCHPAD: Address = address!("fcd61b25bbf3abd6cf0070d6328e351cc30eec9f");
pub const SEL_FCD6_BUY_ETH: [u8; 4] = [0xde, 0x15, 0x91, 0x48];
pub const SEL_FCD6_SELL: [u8; 4] = [0xf9, 0x9d, 0xf3, 0xd4];
pub const D41C_LAUNCH: Address = address!("d41c40effc5f122377a88f8c9974b034b571ad95");
pub const SEL_D41C_BUY: [u8; 4] = [0xd6, 0xfe, 0xbd, 0xe8];
pub const EB3F_LAUNCHPAD: Address = address!("eb3feed2716cf0eeada05b22e67424794e1f5a80");
pub const SEL_EB3F_BUY: [u8; 4] = [0xcc, 0xe7, 0xec, 0x13];
pub const DAG_ROUTER_6E2A: Address = address!("6e2a35a7ad683cf634d91492d73bb7ff774c6919");
pub const SEL_DAG_SWAP_TO: [u8; 4] = [0x0c, 0x30, 0x7f, 0x76];
pub const LAUNCH_E33E: Address = address!("e33e9e479df8802cb0866d5d05258bec4cf62948");
pub const SEL_LAUNCH_AND_BUY: [u8; 4] = [0xf8, 0x5f, 0x8e, 0x41];
pub const LAUNCH_A5AA: Address = address!("a5aab3f0c6eeadf30ef1d3eb997108e976351feb");
pub const LAUNCH_D9EC: Address = address!("d9ec2db5f3d1b236843925949fe5bd8a3836fccb");
pub const SEL_LAUNCH_TOKEN: [u8; 4] = [0x68, 0x63, 0x99, 0xcb];
pub const LAUNCH_5BD1: Address = address!("5bd1fbe78a78fe8236fa00cf48fbeba74ae34661");
pub const SEL_LAUNCH_7515: [u8; 4] = [0x75, 0x15, 0x4d, 0x70];
pub const BOT_E91F: Address = address!("00000000e91fc5bad977c0cc4ad60557c06886a2");
pub const SEL_BOT_1DCD: [u8; 4] = [0x1d, 0xcd, 0x4d, 0xad];
pub const PANCAKE_ROUTER_56B2: Address = address!("56b2e2ee0487223663b458cf3492bccbe04536f2");
pub const SEL_PANCAKE_EIS: [u8; 4] = [0x41, 0x4b, 0xf3, 0x89];

/// (router, selector, reason) for every claimed-but-reasoned arm.
const REASONED: [(Address, [u8; 4], UnadaptedReason); 11] = [
    (
        FCD6_LAUNCHPAD,
        SEL_FCD6_BUY_ETH,
        UnadaptedReason::ForeignVenue,
    ),
    (FCD6_LAUNCHPAD, SEL_FCD6_SELL, UnadaptedReason::ForeignVenue),
    (D41C_LAUNCH, SEL_D41C_BUY, UnadaptedReason::ForeignVenue),
    (EB3F_LAUNCHPAD, SEL_EB3F_BUY, UnadaptedReason::ForeignVenue),
    (
        DAG_ROUTER_6E2A,
        SEL_DAG_SWAP_TO,
        UnadaptedReason::NoPoolInCalldata,
    ),
    (
        LAUNCH_E33E,
        SEL_LAUNCH_AND_BUY,
        UnadaptedReason::LaunchWithoutPool,
    ),
    (
        LAUNCH_A5AA,
        SEL_LAUNCH_TOKEN,
        UnadaptedReason::LaunchWithoutPool,
    ),
    (
        LAUNCH_D9EC,
        SEL_LAUNCH_TOKEN,
        UnadaptedReason::LaunchWithoutPool,
    ),
    (
        LAUNCH_5BD1,
        SEL_LAUNCH_7515,
        UnadaptedReason::LaunchWithoutPool,
    ),
    (BOT_E91F, SEL_BOT_1DCD, UnadaptedReason::Unpinned),
    // pool 0xa25f973d… factory 0xEce6eCd6…, poolDeployer 0x5952F5D5…; init hash unknown.
    (
        PANCAKE_ROUTER_56B2,
        SEL_PANCAKE_EIS,
        UnadaptedReason::NoFactoryMatch,
    ),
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
fn word_u8(input: &[u8], i: usize) -> Option<u8> {
    let w = word(input, i)?;
    if w[..31].iter().any(|b| *b != 0) {
        return None;
    }
    Some(w[31])
}

/// Token named by the calldata for evidence/census purposes (never a fire input).
pub fn pinned_token(tx: &FeedTx) -> Option<Address> {
    match tx.selector() {
        SEL_EB3F_BUY if tx.to == EB3F_LAUNCHPAD => word_addr(&tx.input, 0),
        SEL_DAG_SWAP_TO if tx.to == DAG_ROUTER_6E2A => word_addr(&tx.input, 2),
        _ => None,
    }
}

fn is_steps(tx: &FeedTx) -> bool {
    (tx.to == STEPS_ROUTER_9F0B || tx.to == STEPS_ROUTER_C3B6) && tx.selector() == SEL_STEPS
}

/// `(uint256 amountIn, uint256 amountOutMin, Step[] steps, uint256 deadline, uint256 feeBps, …)`
/// `Step = (address tokenIn, address tokenOut, uint8 venue, uint24 fee, uint256, uint256, uint256)`.
fn decode_steps(tx: &FeedTx) -> Result<LeaderTrade, UnadaptedReason> {
    let input = &tx.input;
    let amount_in_word = word_u(input, 0).ok_or(UnadaptedReason::UnknownOp)?;
    let amount_out_min = word_u(input, 1).ok_or(UnadaptedReason::UnknownOp)?;
    let off = word_u(input, 2).ok_or(UnadaptedReason::UnknownOp)?;
    if off != U256::from(0x120) {
        return Err(UnadaptedReason::Unpinned);
    }
    let n = word_u(input, 9).ok_or(UnadaptedReason::UnknownOp)?;
    if n.is_zero() || n > U256::from(6) {
        return Err(UnadaptedReason::UnknownOp);
    }
    let n = n.to::<usize>();
    if input.len() != 4 + 32 * (10 + STEP_WORDS * n) {
        return Err(UnadaptedReason::UnknownOp);
    }
    let mut hops = Vec::with_capacity(n);
    for s in 0..n {
        let b = 10 + STEP_WORDS * s;
        let tin = word_addr(input, b).ok_or(UnadaptedReason::UnknownOp)?;
        let tout = word_addr(input, b + 1).ok_or(UnadaptedReason::UnknownOp)?;
        let venue = word_u8(input, b + 2).ok_or(UnadaptedReason::UnknownOp)?;
        let fee = word_u(input, b + 3).ok_or(UnadaptedReason::UnknownOp)?;
        if venue != STEP_VENUE_V3 {
            return Err(UnadaptedReason::Unpinned);
        }
        let fee = u32::try_from(fee).map_err(|_| UnadaptedReason::UnknownOp)?;
        if !crate::sigma::V3_FEES.contains(&fee) {
            return Err(UnadaptedReason::NoFactoryMatch);
        }
        let (tin, tout) = (
            if tin.is_zero() { WETH } else { tin },
            if tout.is_zero() { WETH } else { tout },
        );
        hops.push(Hop {
            command_type: 1,
            token_in: tin,
            token_out: tout,
            fee,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: v3_pool(tin, tout, fee),
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        });
    }
    let _ = V3_FACTORY; // v3_pool is main-factory CREATE2, matching the router's getPool(0x1f7d7550…)
    if hops.windows(2).any(|w| w[0].token_out != w[1].token_in) {
        return Err(UnadaptedReason::TokenMismatch);
    }
    let first = hops[0].token_in;
    let last = hops[hops.len() - 1].token_out;
    let (is_sell, token, amount_in) = if !tx.value.is_zero() {
        if first != WETH || is_funding_asset(last) {
            return Err(UnadaptedReason::TokenMismatch);
        }
        (false, last, tx.value)
    } else if is_funding_asset(first) && !is_funding_asset(last) {
        (false, last, amount_in_word)
    } else if !is_funding_asset(first) && is_funding_asset(last) {
        (true, first, amount_in_word)
    } else {
        return Err(UnadaptedReason::TokenMismatch);
    };
    Ok(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::Misc,
        token,
        amount_in,
        amount_out_min,
        route: Route::Uniswap(hops),
        min_out_basis: MinOutBasis::Implied,
        is_sell,
        unknown_cmd: 0,
    })
}

pub struct MiscSwap;

impl Venue for MiscSwap {
    fn id(&self) -> VenueId {
        VenueId::Misc
    }
    fn claims(&self, to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        ((to == STEPS_ROUTER_9F0B || to == STEPS_ROUTER_C3B6) && selector == SEL_STEPS)
            || REASONED.iter().any(|(r, s, _)| *r == to && *s == selector)
    }
    fn decode(&self, tx: &FeedTx, _idx: &WarmIndex) -> Decoded {
        if is_steps(tx) {
            return match decode_steps(tx) {
                Ok(t) => Decoded::Exact(t),
                Err(_) => Decoded::None,
            };
        }
        Decoded::None
    }
    fn decode_all(&self, tx: &FeedTx, idx: &WarmIndex) -> Vec<Decoded> {
        vec![self.decode(tx, idx)]
    }
    fn unadapted(&self, tx: &FeedTx) -> Option<UnadaptedReason> {
        if is_steps(tx) {
            return decode_steps(tx).err();
        }
        REASONED
            .iter()
            .find(|(r, s, _)| *r == tx.to && *s == tx.selector())
            .map(|(_, _, reason)| *reason)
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
    use crate::create2::v3_pool;
    use crate::index::WarmIndex;
    use crate::types::{Decoded, Route, USDG, WETH};
    use alloy::primitives::{address, Bytes, B256, U256};

    fn feed(name: &str, to: Address, value: u128) -> FeedTx {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        FeedTx {
            tx_hash: B256::repeat_byte(0x3c),
            from: address!("80c9faf6ee0538f7a11be306e73b365bb092b56f"),
            to,
            value: U256::from(value),
            input: Bytes::from(std::fs::read(dir.join(format!("{name}.bin"))).unwrap()),
        }
    }

    #[test]
    fn steps_router_three_v3_hops_create2_on_main_factory() {
        // tx 0x18848732…: value 1085160893656500; steps WETH→USDG/100, USDG→0x4a0e…/500, 0x4a0e…→0xc1a0…/10000
        let f = feed("steps_80c9_1884", STEPS_ROUTER_9F0B, 1_085_160_893_656_500);
        let Decoded::Exact(t) = MiscSwap.decode(&f, &WarmIndex::default()) else {
            panic!()
        };
        assert!(!t.is_sell);
        assert_eq!(
            t.token,
            address!("c1a0fce1027c6857ebffe2377f3b6977cc782df9")
        );
        assert_eq!(
            t.amount_in, f.value,
            "size is msg.value; word0 is value minus the router's 1% fee"
        );
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 3);
        let mid = address!("4a0e65a3eccec6dbe60ae065f2e7bb85fae35eea");
        assert_eq!(
            (h[0].command_type, h[0].fee, h[0].payer),
            (1, 100, v3_pool(WETH, USDG, 100))
        );
        assert_eq!((h[1].fee, h[1].payer), (500, v3_pool(USDG, mid, 500)));
        assert_eq!(
            (h[2].fee, h[2].payer),
            (10_000, v3_pool(mid, t.token, 10_000))
        );
        // receipt: V3Swap on 0x52e65b17…, 0xc6128433…, 0x176d7d0a…
        assert!(h[0].payer.as_slice().starts_with(&[0x52, 0xe6, 0x5b, 0x17]));
        assert!(h[1].payer.as_slice().starts_with(&[0xc6, 0x12, 0x84, 0x33]));
        assert!(h[2].payer.as_slice().starts_with(&[0x17, 0x6d, 0x7d, 0x0a]));
    }

    #[test]
    fn steps_router_unknown_venue_code_is_unpinned() {
        let mut f = feed("steps_80c9_1884", STEPS_ROUTER_9F0B, 1_085_160_893_656_500);
        let mut input = f.input.to_vec();
        input[4 + 32 * 12 + 31] = 2; // step[0].venue = 2
        f.input = Bytes::from(input);
        assert!(matches!(
            MiscSwap.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(MiscSwap.unadapted(&f), Some(UnadaptedReason::Unpinned));
    }

    #[test]
    fn steps_router_claims_both_routers_only() {
        let idx = WarmIndex::default();
        assert!(MiscSwap.claims(STEPS_ROUTER_9F0B, SEL_STEPS, &idx));
        assert!(MiscSwap.claims(STEPS_ROUTER_C3B6, SEL_STEPS, &idx));
        assert!(!MiscSwap.claims(Address::repeat_byte(0x99), SEL_STEPS, &idx));
    }

    #[test]
    fn eb3f_buy_is_foreign_venue_with_pinned_token() {
        let f = feed(
            "misc_80c9_eb3f_buy_d752",
            EB3F_LAUNCHPAD,
            200_000_000_000_000_000,
        );
        assert!(matches!(
            MiscSwap.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(MiscSwap.unadapted(&f), Some(UnadaptedReason::ForeignVenue));
        assert_eq!(
            pinned_token(&f),
            Some(address!("a138975b14f1f6bb595715c77e22ea9ed2732a99"))
        );
    }

    #[test]
    fn dag_swap_to_is_no_pool_in_calldata_and_names_the_token() {
        let f = feed("misc_547dd6_dag_d79e", DAG_ROUTER_6E2A, 0);
        assert_eq!(
            MiscSwap.unadapted(&f),
            Some(UnadaptedReason::NoPoolInCalldata)
        );
        assert_eq!(
            pinned_token(&f),
            Some(address!("4ea005168d7f09a7a0ba9d1def21a479950e44c2"))
        );
    }

    #[test]
    fn launches_are_launch_without_pool() {
        for (to, sel) in [
            (LAUNCH_E33E, SEL_LAUNCH_AND_BUY),
            (LAUNCH_A5AA, SEL_LAUNCH_TOKEN),
            (LAUNCH_D9EC, SEL_LAUNCH_TOKEN),
            (LAUNCH_5BD1, SEL_LAUNCH_7515),
        ] {
            let f = FeedTx {
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                to,
                value: U256::ZERO,
                input: Bytes::from(sel.to_vec()),
            };
            assert!(MiscSwap.claims(to, sel, &WarmIndex::default()));
            assert_eq!(
                MiscSwap.unadapted(&f),
                Some(UnadaptedReason::LaunchWithoutPool),
                "{to}"
            );
        }
    }

    #[test]
    fn fcd6_and_d41c_are_foreign_venue() {
        for (to, sel) in [
            (FCD6_LAUNCHPAD, SEL_FCD6_BUY_ETH),
            (FCD6_LAUNCHPAD, SEL_FCD6_SELL),
            (D41C_LAUNCH, SEL_D41C_BUY),
        ] {
            let f = FeedTx {
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                to,
                value: U256::ZERO,
                input: Bytes::from(sel.to_vec()),
            };
            assert_eq!(MiscSwap.unadapted(&f), Some(UnadaptedReason::ForeignVenue));
        }
    }

    #[test]
    fn bot_1dcd_is_unpinned_and_pancake_56b2_is_no_factory_match() {
        let f = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::ZERO,
            to: BOT_E91F,
            value: U256::ZERO,
            input: Bytes::from(SEL_BOT_1DCD.to_vec()),
        };
        assert_eq!(MiscSwap.unadapted(&f), Some(UnadaptedReason::Unpinned));
        let g = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::ZERO,
            to: PANCAKE_ROUTER_56B2,
            value: U256::ZERO,
            input: Bytes::from(SEL_PANCAKE_EIS.to_vec()),
        };
        assert_eq!(
            MiscSwap.unadapted(&g),
            Some(UnadaptedReason::NoFactoryMatch)
        );
    }

    #[test]
    fn batch_transfer_selectors_are_no_longer_claimed() {
        let idx = WarmIndex::default();
        assert!(!MiscSwap.claims(
            address!("3f43479c8536f7ee8180d0f67a050980dc5bc8c8"),
            [0x20, 0x65, 0x1d, 0x5d],
            &idx
        ));
        assert!(!MiscSwap.claims(
            address!("3f43479c8536f7ee8180d0f67a050980dc5bc8c8"),
            [0x66, 0xf6, 0x58, 0xe9],
            &idx
        ));
    }
}
