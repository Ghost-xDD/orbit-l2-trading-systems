//! Sigma `0x08c1284c` venue. Hops come from `sigma_grammar`; a hop is Exact only
//! when its inline pool CREATE2-matches a known factory. Curve / foreign / limit
//! hops return a reason. Never scan, never invent a fee.

use crate::create2::{
    v2_pair, v3_clone_pool, v3_pool_on, V3_CLONE_INIT_C062, V3_FACTORY, V3_FACTORY_C062,
    V3_FACTORY_E519,
};
use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::sigma_grammar::{self as grammar, HopVenue};
use crate::types::{
    is_funding_asset, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop, LeaderTrade, MinOutBasis,
    Position, Route, UnadaptedReason, VenueId, POOL_MANAGER, WETH,
};
use crate::venue::Venue;
use alloy::primitives::{Address, U256};

pub use crate::sigma_grammar::SIGMA_SEL;

/// Fee tiers deployed on this chain's V3 factories (main + E519 share the init hash).
/// Ordered by corpus frequency so the common case matches on the first keccak pair.
pub const V3_FEES: [u32; 5] = [100, 500, 10_000, 3_000, 200];
/// Tick spacings seen on `V3_FACTORY_C062` clone pools (salt = tick). `_swapV3` calls
/// the inline pool directly, so `fee` is informational for these hops.
pub const C062_TICKS: [u32; 7] = [60, 10, 200, 2_000, 1, 50, 100];

fn as_weth(a: Address) -> Address {
    if a.is_zero() {
        WETH
    } else {
        a
    }
}

fn v3_hop(token_in: Address, token_out: Address, pool: Address) -> Result<Hop, UnadaptedReason> {
    let (tin, tout) = (as_weth(token_in), as_weth(token_out));
    let base = Hop {
        command_type: 1,
        token_in: tin,
        token_out: tout,
        fee: 0,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: pool,
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    };
    for factory in [V3_FACTORY, V3_FACTORY_E519] {
        for fee in V3_FEES {
            if v3_pool_on(factory, tin, tout, fee) == pool {
                return Ok(Hop { fee, ..base });
            }
        }
    }
    for tick in C062_TICKS {
        if v3_clone_pool(V3_FACTORY_C062, V3_CLONE_INIT_C062, tin, tout, tick) == pool {
            return Ok(Hop {
                tick_spacing: tick as i32,
                ..base
            });
        }
    }
    Err(UnadaptedReason::NoFactoryMatch)
}

fn v2_hop(token_in: Address, token_out: Address, pair: Address) -> Result<Hop, UnadaptedReason> {
    let (tin, tout) = (as_weth(token_in), as_weth(token_out));
    if v2_pair(tin, tout) != pair {
        return Err(UnadaptedReason::NoFactoryMatch);
    }
    Ok(Hop {
        command_type: 0,
        token_in: tin,
        token_out: tout,
        fee: 0,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: pair,
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    })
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

/// Exact trade or the reason it is not. Pure calldata.
pub fn decode_sigma(tx: &FeedTx) -> Result<LeaderTrade, UnadaptedReason> {
    let prog = grammar::parse(&tx.input).map_err(|_| UnadaptedReason::UnknownOp)?;
    let raw = grammar::raw_hops(&prog);
    if raw.is_empty() {
        return Err(UnadaptedReason::UnknownOp);
    }
    let addrs = &prog.header.addrs;
    if addrs.len() < 2 {
        return Err(UnadaptedReason::UnknownOp);
    }
    let is_sell = !grammar::is_buy(&prog);
    let mut hops = Vec::with_capacity(raw.len());
    for h in &raw {
        let hop = match h.venue {
            HopVenue::V2 { pair, .. } => v2_hop(h.token_in, h.token_out, pair)?,
            HopVenue::V3 { pool } => v3_hop(h.token_in, h.token_out, pool)?,
            HopVenue::V4 {
                fee,
                tick_spacing,
                hooks,
            } => v4_hop(h.token_in, h.token_out, fee, tick_spacing, hooks),
            HopVenue::Curve => return Err(UnadaptedReason::CurveHopB1),
            HopVenue::Foreign(_) => return Err(UnadaptedReason::ForeignVenue),
            HopVenue::Limit => return Err(UnadaptedReason::Unpinned),
        };
        hops.push(hop);
    }
    let (token, declared, funding_side) = if is_sell {
        (hops[0].token_in, addrs[0], hops[hops.len() - 1].token_out)
    } else {
        (hops[hops.len() - 1].token_out, addrs[1], hops[0].token_in)
    };
    if token != declared || is_funding_asset(token) || !is_funding_asset(funding_side) {
        return Err(UnadaptedReason::TokenMismatch);
    }
    let amount_in = if is_sell {
        prog.header.amount
    } else {
        if tx.value != prog.header.amount {
            return Err(UnadaptedReason::UnknownOp);
        }
        tx.value
    };
    if amount_in.is_zero() {
        return Err(UnadaptedReason::UnknownOp);
    }
    Ok(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::Sigma,
        token,
        amount_in,
        amount_out_min: U256::from(1),
        min_out_basis: MinOutBasis::AbsoluteFloor,
        route: Route::Uniswap(hops),
        is_sell,
        unknown_cmd: 0,
    })
}

pub struct SigmaVenue;

impl Venue for SigmaVenue {
    fn id(&self) -> VenueId {
        VenueId::Sigma
    }
    fn claims(&self, _to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        selector == SIGMA_SEL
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
        match decode_sigma(tx) {
            Ok(t) => vec![Decoded::Exact(t)],
            Err(_) => vec![Decoded::None],
        }
    }
    fn unadapted(&self, tx: &FeedTx) -> Option<UnadaptedReason> {
        decode_sigma(tx).err()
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
    use crate::create2::{v3_pool, v3_pool_on, V3_FACTORY_E519};
    use crate::index::WarmIndex;
    use crate::types::{Decoded, Route, UnadaptedReason, POOL_MANAGER, USDG};
    use alloy::primitives::{address, Bytes, B256};
    use std::str::FromStr;

    fn feed(name: &str) -> FeedTx {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        let meta: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("sigma_fixtures.json")).unwrap(),
        )
        .unwrap();
        let m = &meta[name];
        FeedTx {
            tx_hash: B256::from_str(m["tx_hash"].as_str().unwrap()).unwrap(),
            from: Address::from_str(m["from"].as_str().unwrap()).unwrap(),
            to: Address::from_str(m["to"].as_str().unwrap()).unwrap(),
            value: U256::from_str(m["value"].as_str().unwrap()).unwrap(),
            input: Bytes::from(std::fs::read(dir.join(format!("{name}.bin"))).unwrap()),
        }
    }

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    #[test]
    fn live_revert_is_curve_hop_b1_not_v3_10000() {
        let f = feed("sigma_live_revert_e2a4");
        assert_eq!(decode_sigma(&f).unwrap_err(), UnadaptedReason::CurveHopB1);
        assert!(matches!(
            SigmaVenue.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(SigmaVenue.unadapted(&f), Some(UnadaptedReason::CurveHopB1));
    }

    #[test]
    fn ca16_is_exact_two_v3_hops_to_e8f0() {
        let t = decode_sigma(&feed("sigma_ca16_two_v3")).unwrap();
        assert!(!t.is_sell);
        assert!(t.token.as_slice().starts_with(&[0xe8, 0xf0, 0x34, 0xe2]));
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].command_type, 1);
        assert_eq!(
            h[0].payer,
            address!("ddcbba3666f578e3f09516f21ff85bfee859ab5e")
        );
        assert_eq!(h[0].fee, 500);
        assert_eq!(h[0].token_in, WETH);
        assert_eq!(h[1].command_type, 1);
        assert_eq!(h[1].token_out, t.token);
        assert_eq!(t.amount_in, feed("sigma_ca16_two_v3").value);
        assert_eq!(t.min_out_basis, MinOutBasis::AbsoluteFloor);
        SigmaVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn v4_hook_buy_is_exact_ct2_with_pool_key() {
        let t = decode_sigma(&feed("sigma_v4_hook_buy_060e")).unwrap();
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].command_type, 2);
        assert!(h[0].token_in.is_zero());
        assert_eq!((h[0].fee, h[0].tick_spacing), (0, 200));
        assert_eq!(
            h[0].hooks,
            address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        );
        assert_eq!(h[0].pool_manager, POOL_MANAGER);
        SigmaVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn v4_sell_is_exact_and_reverses_to_native() {
        let t = decode_sigma(&feed("sigma_v4_sell_d2c9")).unwrap();
        assert!(t.is_sell);
        assert_eq!(
            t.token,
            address!("33aa190de50a8b02e5bb80d1bfef39b2d0fc4152")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h[0].token_in, t.token);
        assert!(h[0].token_out.is_zero());
        assert!(t.amount_in > U256::from(1));
    }

    #[test]
    fn v2_buy_is_exact_ct0_with_create2_pair() {
        let t = decode_sigma(&feed("sigma_v2_buy_db15")).unwrap();
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h[0].command_type, 0);
        assert_eq!(h[0].payer, crate::create2::v2_pair(WETH, t.token));
        assert_eq!(
            t.token,
            address!("8620b1ed6ab043b4de85597b74c333e0df50a63e")
        );
    }

    #[test]
    fn curve_only_buy_and_sell_are_curve_hop_b1() {
        assert_eq!(
            decode_sigma(&feed("sigma_curve_buy_db5f")).unwrap_err(),
            UnadaptedReason::CurveHopB1
        );
        assert_eq!(
            decode_sigma(&feed("sigma_curve_sell_421e")).unwrap_err(),
            UnadaptedReason::CurveHopB1
        );
    }

    #[test]
    fn flap_is_foreign_venue() {
        assert_eq!(
            decode_sigma(&feed("sigma_flap_a200")).unwrap_err(),
            UnadaptedReason::ForeignVenue
        );
    }

    #[test]
    fn v3_then_v4_is_exact_with_v3_fee_recovered_from_create2() {
        let t = decode_sigma(&feed("sigma_v3_v4_buy_c8c5")).unwrap();
        let Route::Uniswap(h) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].command_type, 1);
        assert_eq!(
            h[0].payer,
            v3_pool(
                WETH,
                address!("117cc2133c37b721f49de2a7a74833232b3b4c0c"),
                500
            )
        );
        assert_eq!(h[1].command_type, 2);
        SigmaVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn unmatched_pool_is_no_factory_match_never_invented() {
        let mut f = feed("sigma_ca16_two_v3");
        let mut raw = f.input.to_vec();
        // flip one byte inside the first inline pool (ddcb…) so no factory matches
        let pos = raw
            .windows(20)
            .position(|w| w == address!("ddcbba3666f578e3f09516f21ff85bfee859ab5e").as_slice())
            .unwrap();
        raw[pos + 19] ^= 0x01;
        f.input = Bytes::from(raw);
        assert_eq!(
            decode_sigma(&f).unwrap_err(),
            UnadaptedReason::NoFactoryMatch
        );
    }

    #[test]
    fn value_mismatch_is_rejected() {
        let mut f = feed("sigma_ca16_two_v3");
        f.value = f.value + U256::from(1);
        assert_eq!(decode_sigma(&f).unwrap_err(), UnadaptedReason::UnknownOp);
    }

    #[test]
    fn e519_and_c062_pools_match_their_factories() {
        // pinned from the corpus: 0x9d590437… is a C062 clone at tick 10 (USDG / 0x4a0e65a3…)
        let meme = address!("4a0e65a3eccec6dbe60ae065f2e7bb85fae35eea");
        let h = v3_hop(
            USDG,
            meme,
            address!("9d590437abaae12cf9fe0627caf4cfd633152599"),
        )
        .unwrap();
        assert_eq!((h.fee, h.tick_spacing), (0, 10));
        assert_eq!(
            h.payer,
            address!("9d590437abaae12cf9fe0627caf4cfd633152599")
        );
        // and an E519 pool from the same corpus round-trips through v3_pool_on
        let p = v3_pool_on(V3_FACTORY_E519, WETH, meme, 10_000);
        assert_eq!(v3_hop(WETH, meme, p).unwrap().fee, 10_000);
    }

    #[test]
    fn legacy_fixture_sigma_2fd1_buy_is_reasoned_not_exact_by_scan() {
        let raw = include_bytes!("../testdata/sigma_2fd1_buy.bin");
        let f = FeedTx {
            tx_hash: B256::repeat_byte(0x08),
            from: address!("2fd1887e5d99014cb0b8884f06560ed20d65003d"),
            to: address!("55c20f86d1aac3282782ab7646e704cdbaf36599"),
            value: U256::from(500_000_000_000_000_000u128),
            input: Bytes::copy_from_slice(raw),
        };
        assert!(SigmaVenue.claims(f.to, f.selector(), &WarmIndex::default()));
        match decode_sigma(&f) {
            Ok(t) => {
                let Route::Uniswap(h) = &t.route else {
                    panic!("uniswap")
                };
                // No hop may carry the old stub's invented pool: every V3 hop's pool
                // must CREATE2-match one of the three factories for *its own* fee.
                for x in h.iter().filter(|x| x.command_type == 1) {
                    assert!(
                        v3_hop(x.token_in, x.token_out, x.payer).is_ok(),
                        "hop pool {} is not a known-factory V3 pool",
                        x.payer
                    );
                }
                assert_eq!(
                    t.token,
                    crate::sigma_grammar::parse(&f.input).unwrap().header.addrs[1]
                );
            }
            Err(r) => assert!(matches!(
                r,
                UnadaptedReason::CurveHopB1
                    | UnadaptedReason::ForeignVenue
                    | UnadaptedReason::Unpinned
            )),
        }
    }
}
