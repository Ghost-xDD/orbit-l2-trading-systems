//! 0x39ecce49 hop-array family. Parse hops; resolve each to V2/V3/V4 the
//! swapper already encodes. Never invent a pool. Never take word1 as the token.

use crate::create2::{
    v2_pair, v3_clone_pool, v3_pool, v3_pool_on, V3_CLONE_INIT_C062, V3_FACTORY_C062,
    V3_FACTORY_E519,
};
use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::instant::CAF681;
use crate::types::{
    is_funding_asset, plausible_meme, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop,
    LeaderTrade, MinOutBasis, Position, Route, UnadaptedReason, VenueId, POOL_MANAGER, WETH,
};
use crate::ur::{UR_ROUTER, UR_ROUTER_2};
use crate::venue::Venue;
use alloy::primitives::{address, Address, U256};

pub const X39_SEL: [u8; 4] = [0x39, 0xec, 0xce, 0x49];

const INNER_V2_89E5: Address = address!("89e5db8b5aa49aa85ac63f691524311aeb649eba");
const INNER_V3_B2D8: Address = address!("b2d8ed81e79eb64a0751352459ec215fbafad669");
const INNER_C062: Address = address!("c062b870e813fca720f1e002c234369ab3ab9415");
/// C062 clone ticks seen in calldata on the rostered tapes (80c9: 200; 3a13: 2000;
/// Sigma inline pools: 10, 60, 200, 2000). The pool is always the CREATE2 clone for the
/// tick — nothing is invented. Any other tick → unresolved.
const C062_TICKS: [u32; 4] = [10, 60, 200, 2000];
/// Informational only: `_swapV3` uses `hop.pool`, not the fee.
const C062_FEE: u32 = 3_000;

/// Pons factory as an x39 inner: a bonding-curve hop. Resolves to a kind-3 hop only
/// when `encode::caps().pons_curve` (the deployed swapper has `_swapCurve`); otherwise
/// `unadapted` reports `CurveHopB1`.
pub const INNER_PONS_7ED: Address = address!("7ed598bcef8bd9edd8c97a195c6d13f40801ec7e");
/// Inners the swapper cannot execute. Each entry is trace-evidenced (callTracer on the
/// named tx, 2026-09-08); none exposes a V2/V3/V4 pool the swapper could use.
const INNER_FOREIGN: [Address; 7] = [
    // Virtuals bonding: `0x706910ff` → 0xca6395246b… `bae7a7b4` (3a13 0xefed4ce5…, 80c9 tape).
    address!("d4ccbfa37e2f35611b3042e4096ad7a3459bd007"),
    // Flap router (Sigma op 0x12 / 80c9 tape).
    address!("26605f322f7ff986f381bb9a6e3f5dab0beaeb09"),
    // Curve-style AMM (80c9 tape).
    address!("46ad6f53a3c26c8027826e2104cf0595b7b24d40"),
    // 3a13 (17 hops): delegatecall 0x03bef27e55… `0x677fdac8` → custom AMM 0x6222789510…
    // `0x2203d44a` pulls USDG + meme; pool not in calldata (0x2366a3e6…).
    address!("676fe82070ca8814a72093e36bedf3cefe71e7b2"),
    // 3a13 (2): `0xbc651188` → V3-fork pool 0x74d6e6a1221b2ae5bb4edefd230b621bbb7b235a,
    // factory 0x16494A80E08Bcb9285D87b67149d7b01774D82F8 (dynamic fee 3595, tick 60); not a known factory (0x1ace4447…).
    address!("8971d5a8f950f021e97583855925b021bfae2b35"),
    // 3a13 (1): `0xa026383e` → V3-fork pool 0x660605d0c7b4ee3dbfd80d60343be1fd548d0a96,
    // factory 0xE0c4ceb92d08CA985bB70fe0a22fEb121A9854A8 (fee 400) (0xaf4ed43a…).
    address!("fcbbe2af83f94e7e2a9c35a535b3a04719afd2ae"),
    // 3a13 (1): bonding curve 0x25cc4a0e3d… `0x5f6108ff` pays native (0x52eb5e75…).
    address!("e8cc4431adf8b5a847c113ef0c6af9043219cb37"),
];

const V3_FEES: [u32; 5] = [100, 200, 500, 3_000, 10_000];

fn word(input: &[u8], i: usize) -> Option<U256> {
    let off = 4 + i * 32;
    Some(U256::from_be_slice(input.get(off..off + 32)?))
}

fn word_u(input: &[u8], i: usize) -> Option<usize> {
    let w = word(input, i)?;
    if w > U256::from(u32::MAX) {
        return None;
    }
    Some(w.to::<u32>() as usize)
}

fn addr_word(input: &[u8], i: usize) -> Option<Address> {
    Some(Address::from_word(word(input, i)?.into()))
}

pub fn head_parses(input: &[u8]) -> bool {
    if input.len() < 4 + 5 * 32 || input.get(..4) != Some(&X39_SEL[..]) {
        return false;
    }
    if word_u(input, 2) != Some(0x80) {
        return false;
    }
    let n = match word_u(input, 4) {
        Some(n) if (1..=8).contains(&n) => n,
        _ => return false,
    };
    for i in 0..n {
        let rel = match word_u(input, 5 + i) {
            Some(r) if r % 32 == 0 => r / 32,
            _ => return false,
        };
        let start = 5 + rel;
        if word(input, start).is_none()
            || word(input, start + 1).is_none()
            || word(input, start + 2).is_none()
        {
            return false;
        }
    }
    true
}

struct RawHop {
    token_in: Address,
    token_out: Address,
    inner: Address,
    w4: U256,
    w5: U256,
    hooks: Address,
}

fn raw_hop(input: &[u8], start: usize) -> Option<RawHop> {
    Some(RawHop {
        token_in: addr_word(input, start)?,
        token_out: addr_word(input, start + 1)?,
        inner: addr_word(input, start + 2)?,
        w4: word(input, start + 4)?,
        w5: word(input, start + 5)?,
        hooks: addr_word(input, start + 6)?,
    })
}

fn is_wrap(h: &RawHop) -> bool {
    h.token_in.is_zero() && h.token_out == WETH
}

/// Trailing WETH → native unwrap the x39 router appends to sells (391/873 of 3a13's).
/// Not a swap hop; the swapper's own WETH↔native bridge covers it. Skipped like `is_wrap`,
/// but only as the **last** hop (see `skip_hop`).
fn is_unwrap(h: &RawHop) -> bool {
    h.token_in == WETH && h.token_out.is_zero() && h.inner.is_zero()
}

/// Hops that are not swaps: any wrap, and an unwrap only when it is hop `n-1`. A
/// non-terminal unwrap is not skipped; it falls through to `resolve`, which cannot map
/// inner 0x0, so the row is unresolved (`NoPoolInCalldata`) instead of silently dropped.
fn skip_hop(h: &RawHop, i: usize, n: usize) -> bool {
    is_wrap(h) || (is_unwrap(h) && i + 1 == n)
}

fn is_ur(inner: Address) -> bool {
    inner == UR_ROUTER || inner == UR_ROUTER_2
}

fn as_weth(a: Address) -> Address {
    if a.is_zero() {
        WETH
    } else {
        a
    }
}

/// The inverse for curve hops: x39 calldata names WETH on the quote side, but the
/// router unwraps and pays the curve in native, and `_swapCurve` requires
/// `curve.pairToken() == quote`. Only WETH is rewritten; USDG and ERC20 quotes stay.
fn as_native(a: Address) -> Address {
    if a == WETH {
        Address::ZERO
    } else {
        a
    }
}

/// Kind-3 hop, built exactly as Sigma's (Track B): no pool, no fee, the swapper
/// derives the curve from the meme token.
fn curve_hop(token_in: Address, token_out: Address) -> Hop {
    Hop {
        command_type: 3,
        token_in,
        token_out,
        fee: 0,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: Address::ZERO,
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    }
}

fn v3_fee(w4: U256, w5: U256) -> Option<u32> {
    let a = u32::try_from(w4).ok().filter(|f| V3_FEES.contains(f));
    let b = u32::try_from(w5).ok().filter(|f| V3_FEES.contains(f));
    a.or(b)
}

fn v2_hop(token_in: Address, token_out: Address) -> Hop {
    let token_in = as_weth(token_in);
    let token_out = as_weth(token_out);
    Hop {
        command_type: 0,
        token_in,
        token_out,
        fee: 0,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: v2_pair(token_in, token_out),
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    }
}

fn v3_hop_on(factory: Address, token_in: Address, token_out: Address, fee: u32) -> Hop {
    let token_in = as_weth(token_in);
    let token_out = as_weth(token_out);
    let payer = if factory == V3_FACTORY_E519 {
        v3_pool_on(factory, token_in, token_out, fee)
    } else {
        v3_pool(token_in, token_out, fee)
    };
    Hop {
        command_type: 1,
        token_in,
        token_out,
        fee,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer,
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    }
}

fn v4_hop(
    token_in: Address,
    token_out: Address,
    fee: u32,
    tick_spacing: i32,
    hooks: Address,
) -> Hop {
    Hop {
        command_type: 2,
        token_in,
        token_out,
        fee,
        tick_spacing,
        hooks,
        payer: Address::ZERO,
        pool_manager: POOL_MANAGER,
        execute_in_phase2: true,
    }
}

fn resolve(h: &RawHop) -> Option<Hop> {
    if is_ur(h.inner) {
        let fee = u32::try_from(h.w4).ok().filter(|f| *f <= 0x00ff_ffff)?;
        let tick = i32::try_from(h.w5)
            .ok()
            .filter(|t| *t > 0 && *t <= 10_000)?;
        return Some(v4_hop(h.token_in, h.token_out, fee, tick, h.hooks));
    }
    if h.inner == CAF681 {
        let fee = v3_fee(h.w4, h.w5)?;
        return Some(v3_hop_on(
            crate::create2::V3_FACTORY,
            h.token_in,
            h.token_out,
            fee,
        ));
    }
    if h.inner == INNER_V2_89E5 {
        return Some(v2_hop(h.token_in, h.token_out));
    }
    if h.inner == INNER_V3_B2D8 {
        let fee = v3_fee(h.w4, h.w5)?;
        return Some(v3_hop_on(V3_FACTORY_E519, h.token_in, h.token_out, fee));
    }
    if h.inner == INNER_C062 {
        let tick = u32::try_from(h.w4)
            .ok()
            .or_else(|| u32::try_from(h.w5).ok())?;
        if !C062_TICKS.contains(&tick) {
            return None;
        }
        let token_in = as_weth(h.token_in);
        let token_out = as_weth(h.token_out);
        return Some(Hop {
            command_type: 1,
            token_in,
            token_out,
            fee: C062_FEE,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: v3_clone_pool(
                V3_FACTORY_C062,
                V3_CLONE_INIT_C062,
                token_in,
                token_out,
                tick,
            ),
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        });
    }
    if h.inner == INNER_PONS_7ED {
        // x39 calldata carries WETH on the quote side; the router unwraps and pays the
        // curve in native (curve.pairToken() == address(0) on every native-quoted 3a13
        // curve). _swapCurve requires pairToken == quote, so normalise WETH → native here.
        // USDG-quoted curves (7 buys + 3 sells on the tape) keep USDG; meme-quoted
        // curves keep the ERC20 quote the calldata names. Without caps the hop stays
        // unresolved and `unadapted` reports `CurveHopB1`.
        return crate::encode::caps()
            .pons_curve
            .then(|| curve_hop(as_native(h.token_in), as_native(h.token_out)));
    }
    None
}

fn hops_of(input: &[u8]) -> Option<(U256, U256, Vec<Hop>)> {
    if !head_parses(input) {
        return None;
    }
    let n = word_u(input, 4)?;
    let mut hops = Vec::with_capacity(n);
    for i in 0..n {
        let rel = word_u(input, 5 + i)?;
        let start = 5 + rel / 32;
        let raw = raw_hop(input, start)?;
        if skip_hop(&raw, i, n) {
            continue;
        }
        hops.push(resolve(&raw)?);
    }
    if hops.is_empty() {
        return None;
    }
    Some((word(input, 0)?, word(input, 1)?, hops))
}

/// First hop whose inner router `resolve` cannot map. `None` when the head fails or
/// every hop resolves.
pub fn unresolved_inner(input: &[u8]) -> Option<Address> {
    if !head_parses(input) {
        return None;
    }
    let n = word_u(input, 4)?;
    for i in 0..n {
        let rel = word_u(input, 5 + i)?;
        let start = 5 + rel / 32;
        let raw = raw_hop(input, start)?;
        if skip_hop(&raw, i, n) {
            continue;
        }
        if resolve(&raw).is_none() {
            return Some(raw.inner);
        }
    }
    None
}

fn decode_x39(tx: &FeedTx) -> Option<LeaderTrade> {
    let (amount_word, min_out, hops) = hops_of(&tx.input)?;
    let first = hops.first()?;
    let last = hops.last()?;
    let is_sell = !is_funding_asset(first.token_in);
    let token = if is_sell {
        first.token_in
    } else {
        last.token_out
    };
    if !plausible_meme(token) {
        return None;
    }
    let amount = if is_sell {
        if amount_word.is_zero() {
            U256::from(1)
        } else {
            amount_word
        }
    } else if !tx.value.is_zero() {
        tx.value
    } else if !amount_word.is_zero() {
        amount_word
    } else {
        return None;
    };
    Some(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::X39,
        token,
        amount_in: amount,
        amount_out_min: if min_out.is_zero() {
            U256::from(1)
        } else {
            min_out
        },
        min_out_basis: if min_out <= U256::from(1) {
            MinOutBasis::AbsoluteFloor
        } else {
            MinOutBasis::Implied
        },
        route: Route::Uniswap(hops),
        is_sell,
        unknown_cmd: 0,
    })
}

pub struct X39Venue;

impl Venue for X39Venue {
    fn id(&self) -> VenueId {
        VenueId::X39
    }
    fn claims(&self, _to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        selector == X39_SEL
    }
    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded {
        self.decode_all(tx, idx)
            .into_iter()
            .next()
            .unwrap_or(Decoded::None)
    }
    fn decode_all(&self, tx: &FeedTx, idx: &WarmIndex) -> Vec<Decoded> {
        if !self.claims(tx.to, tx.selector(), idx) {
            return vec![Decoded::None];
        }
        match decode_x39(tx) {
            Some(t) => vec![Decoded::Exact(t)],
            None => vec![Decoded::None],
        }
    }
    fn unadapted(&self, tx: &FeedTx) -> Option<UnadaptedReason> {
        if !head_parses(&tx.input) {
            return Some(UnadaptedReason::UnknownOp);
        }
        Some(match unresolved_inner(&tx.input) {
            Some(inner) if inner == INNER_PONS_7ED => UnadaptedReason::CurveHopB1,
            Some(inner) if INNER_FOREIGN.contains(&inner) => UnadaptedReason::ForeignVenue,
            Some(_) => UnadaptedReason::NoPoolInCalldata,
            None => UnadaptedReason::TokenMismatch,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::create2::v2_pair;
    use crate::index::WarmIndex;
    use crate::types::plausible_meme;
    use alloy::primitives::{address, Bytes, B256};

    fn fx(name: &str) -> (Vec<u8>, U256) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        let m: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("x39_3a13_fixtures.json")).unwrap(),
        )
        .unwrap();
        let bytes =
            std::fs::read(dir.join(format!("{name}.bin"))).unwrap_or_else(|_| panic!("{name}"));
        let value = U256::from_str_radix(m[name]["value"].as_str().unwrap(), 10).unwrap();
        (bytes, value)
    }

    fn feed_v(bin: &[u8], value: U256) -> FeedTx {
        let mut f = feed(bin, 1);
        f.value = value;
        f
    }

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    fn feed(bin: &[u8], value: u128) -> FeedTx {
        FeedTx {
            tx_hash: B256::repeat_byte(0x39),
            from: address!("80c9faf6ee0538f7a11be306e73b365bb092b56f"),
            to: address!("1319402928807ca1188014bd55f43c63eb794f2d"),
            value: U256::from(value),
            input: Bytes::copy_from_slice(bin),
        }
    }

    fn exact(bin: &[u8], value: u128) -> LeaderTrade {
        let f = feed(bin, value);
        match X39Venue.decode(&f, &WarmIndex::default()) {
            Decoded::Exact(t) => t,
            other => panic!("expected Exact, got {other:?}"),
        }
    }

    fn none(bin: &[u8], value: u128) {
        let f = feed(bin, value);
        assert!(
            matches!(X39Venue.decode(&f, &WarmIndex::default()), Decoded::None),
            "expected None"
        );
    }

    #[test]
    fn head_parses_three_80c9_fixtures() {
        assert!(head_parses(include_bytes!(
            "../testdata/x39_80c9_buy_ur_hop.bin"
        )));
        assert!(head_parses(include_bytes!(
            "../testdata/x39_80c9_sell_ur_hop.bin"
        )));
        assert!(head_parses(include_bytes!(
            "../testdata/x39_80c9_buy_caf681_2hop.bin"
        )));
    }

    #[test]
    fn smashed_head_is_none() {
        let mut raw = include_bytes!("../testdata/x39_80c9_buy_ur_hop.bin").to_vec();
        raw[4 + 64 + 31] = 0x00; // smash word2 = 0x80
        assert!(!head_parses(&raw));
        let f = feed(&raw, 1);
        assert!(matches!(
            X39Venue.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
    }

    #[test]
    fn x39_80c9_buy_ur_is_v4_not_v3_200() {
        let t = exact(include_bytes!("../testdata/x39_80c9_buy_ur_hop.bin"), 1);
        assert!(!t.is_sell);
        assert_eq!(
            t.token,
            address!("1be20dd03fc337917d4517916cc4f29dbe57a5b7")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].command_type, 2);
        assert!(h[0].token_in.is_zero());
        assert_eq!(h[0].fee, 0);
        assert_eq!(h[0].tick_spacing, 200);
        assert_eq!(
            h[0].hooks,
            address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        );
        assert_eq!(h[0].pool_manager, POOL_MANAGER);
        X39Venue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn x39_80c9_sell_ur_is_v4() {
        let t = exact(include_bytes!("../testdata/x39_80c9_sell_ur_hop.bin"), 0);
        assert!(t.is_sell);
        assert_eq!(
            t.token,
            address!("2deff95b296d148c13dce9117ffa2c38a4b40c6a")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h[0].command_type, 2);
        assert!(h[0].token_out.is_zero());
        assert_eq!((h[0].fee, h[0].tick_spacing), (0, 200));
    }

    #[test]
    fn x39_80c9_buy_caf681_is_v3_10000() {
        let t = exact(
            include_bytes!("../testdata/x39_80c9_buy_caf681_2hop.bin"),
            30_000_000_000_000_000,
        );
        assert!(!t.is_sell);
        assert_eq!(
            t.token,
            address!("acf8c17cf8cbcff88c6cd36aad1cccf29781bdbb")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].command_type, 1);
        assert_eq!(h[0].fee, 10_000);
        assert_eq!(h[0].token_in, WETH);
        assert_eq!(h[0].payer, v3_pool(WETH, t.token, 10_000));
        X39Venue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn x39_2fd1_buy_is_v2_not_min_out() {
        let raw = include_bytes!("../testdata/x39_2fd1_buy.bin");
        let feed = FeedTx {
            tx_hash: B256::repeat_byte(0x39),
            from: address!("2fd1887e5d99014cb0b8884f06560ed20d65003d"),
            to: address!("1319402928807ca1188014bd55f43c63eb794f2d"),
            value: U256::from(100_000_000_000_000_000u128),
            input: Bytes::copy_from_slice(raw),
        };
        assert!(X39Venue.claims(feed.to, feed.selector(), &WarmIndex::default()));
        let Decoded::Exact(t) = X39Venue.decode(&feed, &WarmIndex::default()) else {
            panic!("exact");
        };
        assert!(!t.is_sell);
        assert_eq!(
            t.token,
            address!("8620b1ed6ab043b4de85597b74c333e0df50a63e")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h[0].command_type, 0);
        assert_eq!(h[0].payer, v2_pair(WETH, t.token));
        X39Venue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn x39_3a13_buy_ur_is_v4_not_word1() {
        let t = exact(
            include_bytes!("../testdata/x39_3a13_buy_ur.bin"),
            1_500_000_000_000_000,
        );
        assert_eq!(
            t.token,
            address!("dee52f2ab639b6942b0d0f0565400b93b7a0fbe5")
        );
        assert_ne!(
            t.token,
            address!("0000000000000000000000ce9b0ffc9affa1dfa0")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h[0].command_type, 2);
        assert_eq!((h[0].fee, h[0].tick_spacing), (0, 200));
        assert_eq!(
            h[0].hooks,
            address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        );
        X39Venue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn x39_3a13_2hop_custom_is_none() {
        none(
            include_bytes!("../testdata/x39_3a13_buy_2hop_a.bin"),
            150_000_000_000_000_000,
        );
        none(
            include_bytes!("../testdata/x39_3a13_buy_2hop_b.bin"),
            100_000_000_000_000_000,
        );
    }

    #[test]
    fn plausible_meme_rejects_min_out_class() {
        assert!(!plausible_meme(address!(
            "0000000000000000001a3de809d644a478dca23d"
        )));
        assert!(!plausible_meme(address!(
            "0000000000000000000000ce9b0ffc9affa1dfa0"
        )));
        assert!(!plausible_meme(address!(
            "0000000000000000000000ce654abdee34012f44"
        )));
        assert!(!plausible_meme(address!(
            "00000000000000000027208bc21d7bca702afb49"
        )));
        assert!(plausible_meme(address!(
            "dee52f2ab639b6942b0d0f0565400b93b7a0fbe5"
        )));
    }

    #[test]
    fn x39_sell_unwrap_hop_is_skipped_not_fatal() {
        // 391/873 of 3a13's sells end with WETH → native, inner 0x0. Before this commit the
        // decoder returned None on that hop (only the wrap direction was skipped) and
        // dropped the whole sell.
        let (bin, v) = fx("x39_3a13_sell_caf_unwrap_2915");
        let Decoded::Exact(t) = X39Venue.decode(&feed_v(&bin, v), &WarmIndex::default()) else {
            panic!("caf681 sell with trailing unwrap must be Exact");
        };
        assert!(t.is_sell);
        assert_eq!(
            t.token,
            address!("bb6fd0c0b84e85b64f4fdb0f80d55a91a28e2394")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 1, "unwrap hop is not a swap hop");
        assert_eq!((h[0].command_type, h[0].fee), (1, 10_000));
        assert_eq!(h[0].token_out, WETH);
        assert_eq!(
            unresolved_inner(&bin),
            None,
            "the 0x0 unwrap inner is not an unresolved inner"
        );
    }

    #[test]
    fn x39_non_terminal_unwrap_is_unresolved_not_skipped() {
        // Same caf681 sell, but the offset table (words 5 and 6, one per hop) is swapped so
        // the unwrap hop comes first and the swap hop last. Only a terminal unwrap is a
        // non-swap hop; anywhere else inner 0x0 is an unresolved inner and the row carries
        // `NoPoolInCalldata` instead of silently losing a hop.
        let (bin, v) = fx("x39_3a13_sell_caf_unwrap_2915");
        assert_eq!(word_u(&bin, 4), Some(2), "fixture is two hops");
        let mut swapped = bin.clone();
        let (a, b) = (4 + 5 * 32, 4 + 6 * 32);
        let w5 = bin[a..a + 32].to_vec();
        let w6 = bin[b..b + 32].to_vec();
        swapped[a..a + 32].copy_from_slice(&w6);
        swapped[b..b + 32].copy_from_slice(&w5);
        assert!(head_parses(&swapped));
        let f = feed_v(&swapped, v);
        assert!(matches!(
            X39Venue.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(unresolved_inner(&swapped), Some(Address::ZERO));
        assert_eq!(
            X39Venue.unadapted(&f),
            Some(UnadaptedReason::NoPoolInCalldata)
        );
        // The original order still decodes: the unwrap is hop n-1 there.
        assert!(matches!(
            X39Venue.decode(&feed_v(&bin, v), &WarmIndex::default()),
            Decoded::Exact(_)
        ));
    }

    #[test]
    fn x39_pons_hops_are_curve_hop_b1_until_caps() {
        for name in ["x39_3a13_buy_pons_1255", "x39_3a13_sell_pons_unwrap_a782"] {
            let (bin, v) = fx(name);
            let f = feed_v(&bin, v);
            assert!(
                matches!(X39Venue.decode(&f, &WarmIndex::default()), Decoded::None),
                "{name}"
            );
            assert_eq!(
                X39Venue.unadapted(&f),
                Some(UnadaptedReason::CurveHopB1),
                "{name}"
            );
            assert_eq!(unresolved_inner(&bin), Some(INNER_PONS_7ED), "{name}");
        }
    }

    const ON: crate::encode::SwapperCaps = crate::encode::SwapperCaps {
        pons_curve: true,
        resolve: false,
    };

    #[test]
    fn x39_pons_buy_is_kind3_native_quote_with_caps() {
        // Calldata says WETH → meme with msg.value > 0; on-chain the router unwraps and
        // calls curve.buy{value}. curve.pairToken() == address(0) (0x8e84d548… for
        // 0x88b21688…), and _swapCurve requires pairToken == quote → the hop must say native.
        crate::encode::with_caps(ON, || {
            let (bin, v) = fx("x39_3a13_buy_pons_1255");
            let Decoded::Exact(t) = X39Venue.decode(&feed_v(&bin, v), &WarmIndex::default()) else {
                panic!("Pons buy is Exact under caps")
            };
            assert!(!t.is_sell);
            assert_eq!(
                t.token,
                address!("88b21688a8bfe71fbcb3ea62fd96dc1f94c25e81")
            );
            assert_eq!(t.amount_in, v, "buy amount is msg.value");
            let Route::Uniswap(h) = &t.route else {
                panic!()
            };
            assert_eq!(h.len(), 1);
            assert_eq!(
                (h[0].command_type, h[0].token_in, h[0].token_out),
                (3, Address::ZERO, t.token)
            );
            assert_eq!((h[0].fee, h[0].tick_spacing), (0, 0));
            assert!(h[0].hooks.is_zero() && h[0].payer.is_zero() && h[0].pool_manager.is_zero());
            assert_eq!(
                unresolved_inner(&bin),
                None,
                "the Pons inner resolves under caps"
            );
            let call = X39Venue
                .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
                .expect("encode kind 3");
            assert!(call.value.is_zero(), "swapper spends its own float");
        });
        let (bin, v) = fx("x39_3a13_buy_pons_1255");
        assert_eq!(
            X39Venue.unadapted(&feed_v(&bin, v)),
            Some(UnadaptedReason::CurveHopB1),
            "caps off"
        );
    }

    #[test]
    fn x39_pons_sell_is_kind3_to_native_and_unwrap_is_skipped() {
        crate::encode::with_caps(ON, || {
            let (bin, v) = fx("x39_3a13_sell_pons_unwrap_a782");
            let Decoded::Exact(t) = X39Venue.decode(&feed_v(&bin, v), &WarmIndex::default()) else {
                panic!("Pons sell is Exact under caps")
            };
            assert!(t.is_sell);
            assert_eq!(
                t.token,
                address!("1b9be4bc07a4fb4591b37ae9f0c639af85cad4c4")
            );
            let Route::Uniswap(h) = &t.route else {
                panic!()
            };
            assert_eq!(
                h.len(),
                1,
                "curve hop only; the WETH→native unwrap is not a hop"
            );
            assert_eq!(
                (h[0].command_type, h[0].token_in, h[0].token_out),
                (3, t.token, Address::ZERO)
            );
        });
    }

    #[test]
    fn x39_foreign_inner_is_foreign_venue() {
        let (bin, v) = fx("x39_3a13_buy_676f_2366");
        let f = feed_v(&bin, v);
        assert!(matches!(
            X39Venue.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(X39Venue.unadapted(&f), Some(UnadaptedReason::ForeignVenue));
        assert_eq!(
            unresolved_inner(&bin),
            Some(address!("676fe82070ca8814a72093e36bedf3cefe71e7b2"))
        );
    }

    #[test]
    fn x39_c062_tick_2000_resolves_to_clone_pool() {
        let (bin, v) = fx("x39_3a13_buy_c062_t2000_0582");
        let Decoded::Exact(t) = X39Venue.decode(&feed_v(&bin, v), &WarmIndex::default()) else {
            panic!("C062 tick 2000 is in calldata; pool is the CREATE2 clone");
        };
        assert!(!t.is_sell);
        assert_eq!(
            t.token,
            address!("79ad8ee46727707cf9a59fd1d26d1f8636f50f37")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h[0].command_type, 1);
        assert_eq!(
            h[0].payer,
            v3_clone_pool(V3_FACTORY_C062, V3_CLONE_INIT_C062, WETH, t.token, 2000)
        );
        // Receipt oracle (Task 9) proves this pool is the Swap emitter on 0x05825eb0….
    }

    #[test]
    fn x39_unresolved_inner_is_reasoned() {
        // 3a13 two-hop custom fixtures are None today; they must carry a reason.
        for bin in [
            &include_bytes!("../testdata/x39_3a13_buy_2hop_a.bin")[..],
            &include_bytes!("../testdata/x39_3a13_buy_2hop_b.bin")[..],
        ] {
            let f = feed(bin, 1);
            assert!(matches!(
                X39Venue.decode(&f, &WarmIndex::default()),
                Decoded::None
            ));
            let r = X39Venue.unadapted(&f).expect("reason");
            assert!(
                matches!(
                    r,
                    UnadaptedReason::CurveHopB1
                        | UnadaptedReason::ForeignVenue
                        | UnadaptedReason::NoPoolInCalldata
                ),
                "{r:?}"
            );
        }
        let mut smashed = include_bytes!("../testdata/x39_80c9_buy_ur_hop.bin").to_vec();
        smashed[4 + 64 + 31] = 0x00;
        assert_eq!(
            X39Venue.unadapted(&feed(&smashed, 1)),
            Some(UnadaptedReason::UnknownOp)
        );
    }

    /// Whole-tape shape check for 3a13 (the census in Task 10 pins the counts): every
    /// x39 row is Exact or carries a reason, and no reason is `NoPoolInCalldata` /
    /// `TokenMismatch` / `UnknownOp` — those would mean an inner or a hop shape this
    /// task did not classify.
    fn tape_3a13_x39_rows() -> Vec<FeedTx> {
        use std::str::FromStr;
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/leader_3a13_30d.jsonl");
        let text = std::fs::read_to_string(path).expect("3a13 tape (Task 7)");
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .filter_map(|line| {
                let v: serde_json::Value = serde_json::from_str(line).unwrap();
                let input = Bytes::from_str(v["input"].as_str().unwrap()).unwrap();
                if input.get(..4) != Some(&X39_SEL[..]) {
                    return None;
                }
                Some(FeedTx {
                    tx_hash: B256::from_str(v["tx_hash"].as_str().unwrap()).unwrap(),
                    from: Address::from_str(v["from"].as_str().unwrap()).unwrap(),
                    to: Address::from_str(v["to"].as_str().unwrap()).unwrap(),
                    value: U256::from_str(v["value"].as_str().unwrap()).unwrap(),
                    input,
                })
            })
            .collect()
    }

    /// `(exact, curve_hop_b1, foreign_venue, unwrap hops, terminal unwrap hops)` for the
    /// 3a13 tape under the caps currently in force on this thread. Panics on any row
    /// that is neither Exact nor one of those two reasons.
    fn tape_3a13_shape() -> (usize, usize, usize, usize, usize) {
        let idx = WarmIndex::default();
        let (mut exact, mut curve, mut foreign) = (0usize, 0usize, 0usize);
        let (mut unwraps, mut terminal_unwraps) = (0usize, 0usize);
        for f in tape_3a13_x39_rows() {
            let input = &f.input;
            if head_parses(input) {
                let n = word_u(input, 4).unwrap();
                for i in 0..n {
                    let start = 5 + word_u(input, 5 + i).unwrap() / 32;
                    if is_unwrap(&raw_hop(input, start).unwrap()) {
                        unwraps += 1;
                        if i + 1 == n {
                            terminal_unwraps += 1;
                        }
                    }
                }
            }
            match X39Venue.decode(&f, &idx) {
                Decoded::Exact(_) => exact += 1,
                _ => match X39Venue.unadapted(&f) {
                    Some(UnadaptedReason::CurveHopB1) => curve += 1,
                    Some(UnadaptedReason::ForeignVenue) => foreign += 1,
                    other => panic!("{:#x}: unclassified x39 row {other:?}", f.tx_hash),
                },
            }
        }
        eprintln!(
            "3a13 x39 (pons_curve={}): exact={exact} curve={curve} foreign={foreign} unwraps={unwraps} terminal={terminal_unwraps}",
            crate::encode::caps().pons_curve
        );
        (exact, curve, foreign, unwraps, terminal_unwraps)
    }

    /// Runs twice: caps off (Task 12 refresh: 1274 / 702 / 23) and caps on (1974 / 0 / 25).
    /// Four rows also route through the foreign inner 0x676f…: two buys (`… → 676f →
    /// curve`) are `ForeignVenue` under either setting because `unresolved_inner` meets
    /// 0x676f first; two sells (`curve → 676f → …`, 0x15d0f0a4…, 0xa9533323…) are
    /// `CurveHopB1` with caps off and `ForeignVenue` with caps on, since the curve now
    /// resolves and the next inner is the one the swapper cannot execute. So caps flip
    /// 702 rows to Exact, not 704.
    #[test]
    fn x39_3a13_tape_every_row_exact_or_classified() {
        if !crate::coverage::has_tape("leader_3a13_30d.jsonl") {
            return;
        }
        crate::encode::with_caps(crate::encode::SwapperCaps::default(), || {
            let (exact, curve, foreign, unwraps, terminal_unwraps) = tape_3a13_shape();
            assert_eq!((exact, curve, foreign), (1274, 702, 23));
            assert!(unwraps >= 300, "unwrap hops on the 3a13 tape: {unwraps}");
            assert_eq!(
                unwraps, terminal_unwraps,
                "every unwrap hop on the tape is the last hop"
            );
        });
        crate::encode::with_caps(ON, || {
            let (exact, curve, foreign, _, _) = tape_3a13_shape();
            assert_eq!((exact, curve, foreign), (1974, 0, 25));
        });
    }

    /// The two sells whose route is `meme → quote-meme (curve) → USDG (0x676f…) → WETH`:
    /// the curve hop resolves under caps, but the 0x676f hop never does, so the row is
    /// `ForeignVenue` — never a mis-encoded Exact with a hop missing.
    #[test]
    fn x39_curve_then_foreign_sell_is_foreign_venue_under_caps() {
        if !crate::coverage::has_tape("leader_3a13_30d.jsonl") {
            return;
        }
        use std::str::FromStr;
        let want = [
            B256::from_str("0x15d0f0a4bafbf48f3eb4755a7a88f6c0c830b7eec237c35b5a6b6659c9bf6469")
                .unwrap(),
            B256::from_str("0xa953332394aa82ea4469b51d690fd2cd8b89245af73413c5f39144583bf9f34e")
                .unwrap(),
        ];
        let rows = tape_3a13_x39_rows();
        for h in want {
            let f = rows.iter().find(|f| f.tx_hash == h).unwrap();
            assert_eq!(X39Venue.unadapted(f), Some(UnadaptedReason::CurveHopB1));
            assert_eq!(unresolved_inner(&f.input), Some(INNER_PONS_7ED));
            crate::encode::with_caps(ON, || {
                assert!(matches!(
                    X39Venue.decode(f, &WarmIndex::default()),
                    Decoded::None
                ));
                assert_eq!(X39Venue.unadapted(f), Some(UnadaptedReason::ForeignVenue));
                assert_eq!(
                    unresolved_inner(&f.input),
                    Some(address!("676fe82070ca8814a72093e36bedf3cefe71e7b2"))
                );
            });
        }
    }

    fn position_of(t: &LeaderTrade, funding_asset: Address) -> Position {
        Position {
            token: t.token,
            amount: U256::from(1),
            funding_asset,
            route: t.route.clone(),
            venue: VenueId::X39,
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
        }
    }

    /// The Pons routes that are not a plain native↔meme curve hop, under caps. `as_native`
    /// rewrites only WETH: a USDG-quoted curve keeps USDG on the quote side, and a
    /// meme→meme route (`WETH → USDG (V3) → quote-meme (V3/V4) → meme (curve)`) keeps the
    /// ERC20 quote the calldata names. Every one of them is contiguous and encodes (buys
    /// via `encode_buy`; sells via `encode_uniswap_sell` on the reversed route) — none
    /// falls back to `NoPoolInCalldata`.
    #[test]
    fn x39_3a13_erc20_quoted_curve_routes_are_contiguous_and_encode_under_caps() {
        if !crate::coverage::has_tape("leader_3a13_30d.jsonl") {
            return;
        }
        crate::encode::with_caps(ON, || {
            let idx = WarmIndex::default();
            let (mut native_buys, mut native_sells) = (0usize, 0usize);
            let (mut usdg_buys, mut usdg_sells) = (0usize, 0usize);
            let (mut meme_buys, mut meme_sells) = (0usize, 0usize);
            for f in tape_3a13_x39_rows() {
                let Decoded::Exact(t) = X39Venue.decode(&f, &idx) else {
                    continue;
                };
                let Route::Uniswap(h) = &t.route else {
                    panic!()
                };
                let Some(curve) = h.iter().find(|x| x.command_type == 3) else {
                    continue;
                };
                assert_eq!(
                    h.iter().filter(|x| x.command_type == 3).count(),
                    1,
                    "{:#x}: one curve hop per route",
                    f.tx_hash
                );
                assert!(
                    curve.token_in != WETH && curve.token_out != WETH,
                    "{:#x}: WETH on a curve hop must be rewritten to native",
                    f.tx_hash
                );
                let quote = if t.is_sell {
                    assert_eq!(
                        h[0].command_type, 3,
                        "{:#x}: sell starts at the curve",
                        f.tx_hash
                    );
                    assert_eq!(curve.token_in, t.token);
                    curve.token_out
                } else {
                    assert_eq!(
                        h.last().unwrap().command_type,
                        3,
                        "{:#x}: buy ends at the curve",
                        f.tx_hash
                    );
                    assert_eq!(curve.token_out, t.token);
                    curve.token_in
                };
                match (t.is_sell, quote) {
                    (false, q) if q.is_zero() => native_buys += 1,
                    (true, q) if q.is_zero() => native_sells += 1,
                    (false, q) if q == crate::types::USDG => usdg_buys += 1,
                    (true, q) if q == crate::types::USDG => usdg_sells += 1,
                    (false, _) => meme_buys += 1,
                    (true, _) => meme_sells += 1,
                }
                if t.is_sell {
                    // The leader's sell route reversed is the buy route a position would
                    // hold; `encode_uniswap_sell` reverses it back and must accept it.
                    let buy_route: Vec<Hop> = h
                        .iter()
                        .rev()
                        .map(|x| Hop {
                            token_in: x.token_out,
                            token_out: x.token_in,
                            ..x.clone()
                        })
                        .collect();
                    let mut p = position_of(&t, buy_route[0].token_in);
                    p.route = Route::Uniswap(buy_route);
                    let call = X39Venue
                        .encode_sell(&p, U256::from(1), U256::from(1), &ctx())
                        .unwrap_or_else(|e| panic!("{:#x} encode_sell {e:?}", f.tx_hash));
                    assert!(call.value.is_zero());
                } else {
                    assert_eq!(
                        t.amount_in, f.value,
                        "{:#x}: buy amount is msg.value",
                        f.tx_hash
                    );
                    let call = X39Venue
                        .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
                        .unwrap_or_else(|e| panic!("{:#x} encode_buy {e:?}", f.tx_hash));
                    assert!(call.value.is_zero());
                }
            }
            eprintln!(
                "3a13 x39 curve routes under caps: native buys={native_buys} sells={native_sells}; usdg buys={usdg_buys} sells={usdg_sells}; erc20-quoted (meme→meme) buys={meme_buys} sells={meme_sells}"
            );
            assert_eq!(
                (
                    native_buys,
                    native_sells,
                    usdg_buys,
                    usdg_sells,
                    meme_buys,
                    meme_sells
                ),
                (392, 281, 7, 3, 9, 8)
            );
            assert_eq!(
                native_buys + native_sells + usdg_buys + usdg_sells + meme_buys + meme_sells,
                700
            );
        });
    }

    #[test]
    fn x39_80c9_buy_tape_fireable_or_known_custom() {
        use std::collections::BTreeSet;
        use std::fs;
        use std::path::Path;
        use std::str::FromStr;

        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/leader_80c9_sent.jsonl");
        let text = fs::read_to_string(path).expect("80c9 tape");
        let custom = [
            address!("d4ccbfa37e2f35611b3042e4096ad7a3459bd007"),
            address!("7ed598bcef8bd9edd8c97a195c6d13f40801ec7e"),
            address!("26605f322f7ff986f381bb9a6e3f5dab0beaeb09"),
            address!("46ad6f53a3c26c8027826e2104cf0595b7b24d40"),
        ];
        let mut x39 = 0usize;
        let mut exact = 0usize;
        let mut leftover: BTreeSet<Address> = BTreeSet::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            let input = Bytes::from_str(v["input"].as_str().unwrap()).unwrap();
            if input.get(..4) != Some(&X39_SEL[..]) {
                continue;
            }
            x39 += 1;
            let value = U256::from_str(v["value"].as_str().unwrap()).unwrap();
            let feed = FeedTx {
                tx_hash: B256::from_str(v["tx_hash"].as_str().unwrap()).unwrap(),
                from: Address::from_str(v["from"].as_str().unwrap()).unwrap(),
                to: Address::from_str(v["to"].as_str().unwrap()).unwrap(),
                value,
                input,
            };
            match X39Venue.decode(&feed, &WarmIndex::default()) {
                Decoded::Exact(t) => {
                    exact += 1;
                    X39Venue
                        .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
                        .unwrap_or_else(|e| panic!("{} encode {e:?}", feed.tx_hash));
                }
                Decoded::None => {
                    leftover.insert(unresolved_inner(&feed.input).expect("leftover inner"));
                }
                Decoded::Partial(_) => panic!("partial {}", feed.tx_hash),
            }
        }
        assert_eq!(x39, 490, "80c9 x39 buy count");
        assert_eq!(exact, 458, "resolved V2/V3/V4 hops");
        for a in &leftover {
            assert!(custom.contains(a), "new unsolved inner {a}");
        }
        for a in custom {
            assert!(leftover.contains(&a), "expected leftover {a}");
        }
        assert_eq!(
            v3_clone_pool(
                V3_FACTORY_C062,
                V3_CLONE_INIT_C062,
                WETH,
                address!("b525b9718243d9fb790d5bdb2313abd746666666"),
                200
            ),
            address!("1602f58e62adb60927ec314145a19617507dfb78")
        );
    }
}
