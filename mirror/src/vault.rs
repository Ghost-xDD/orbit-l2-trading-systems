//! Robinhood L2 vault leaders (917f packed fallback, 2cb2 `0x2bb016c2`).
//!
//! 2cb2 offsets, pinned from six live txs in `testdata/vault/`:
//! - input[10] = 0 buy / 1 sell
//! - input[16..36] = tokenB (USDG, stock, or zero)
//! - input[48..68] = tokenA (meme)
//! - input[68..84] = uint128 BE meme qty on **sells** (equals Transfer). Buys unpinned.

use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::types::{
    is_quote, phase2_execute, plausible_meme, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop,
    LeaderTrade, MinOutBasis, Position, Route, UnadaptedReason, VenueId, PONS_MEME_HOOK,
    POOL_MANAGER, STOCK_QUOTES, USDG, VAULT_2CB2, VAULT_917F, WETH,
};
use crate::venue::Venue;
use alloy::primitives::{address, Address, U256};

pub const SEL_2CB2: [u8; 4] = [0x2b, 0xb0, 0x16, 0xc2];

/// USDG → AAPL V3 hop 0 from `testdata/e492_ct12.bin`.
const AAPL: Address = address!("aF3D76f1834A1d425780943C99Ea8A608f8a93f9");
const AAPL_PAYER: Address = address!("19D55ABa3E5d2C389B7011c634725136dFDcaE33");

pub struct VaultVenue;

impl Venue for VaultVenue {
    fn id(&self) -> VenueId {
        VenueId::Vault
    }

    fn claims(&self, to: Address, selector: [u8; 4], _: &WarmIndex) -> bool {
        to == VAULT_917F || (to == VAULT_2CB2 && selector == SEL_2CB2)
    }

    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded {
        if !self.claims(tx.to, tx.selector(), idx) {
            return Decoded::None;
        }
        match try_trade(tx) {
            Ok(t) => Decoded::Exact(t),
            Err(_) => Decoded::None,
        }
    }

    fn unadapted(&self, tx: &FeedTx) -> Option<UnadaptedReason> {
        match try_trade(tx) {
            Ok(_) => None,
            Err(r) => Some(r),
        }
    }

    fn observe(&self, _: &FeedTx, _: &mut WarmIndex) {}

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

fn addr20(b: &[u8]) -> Address {
    Address::from_slice(b)
}

fn try_trade(tx: &FeedTx) -> Result<LeaderTrade, UnadaptedReason> {
    if tx.to == VAULT_917F {
        decode_917f(tx)
    } else {
        decode_2cb2(tx)
    }
}

fn decode_917f(tx: &FeedTx) -> Result<LeaderTrade, UnadaptedReason> {
    let input = tx.input.as_ref();
    if input.len() != 73 {
        return Err(UnadaptedReason::UnknownOp);
    }
    let flag = input[0];
    let token_a = addr20(&input[1..21]);
    let token_b = addr20(&input[21..41]);
    let hi = U256::from_be_slice(&input[41..57]);
    let lo = U256::from_be_slice(&input[57..73]);
    let is_sell = match flag {
        1 => false,
        2 => true,
        _ => return Err(UnadaptedReason::UnknownOp),
    };
    named_exact(tx, token_a, token_b, is_sell, if is_sell { hi } else { lo })
}

fn decode_2cb2(tx: &FeedTx) -> Result<LeaderTrade, UnadaptedReason> {
    let input = tx.input.as_ref();
    if input.len() != 292 {
        return Err(UnadaptedReason::Unpinned);
    }
    let is_sell = input[10] == 1;
    let token_b = addr20(&input[16..36]);
    let token_a = addr20(&input[48..68]);
    if token_a.is_zero() {
        return Err(UnadaptedReason::Unpinned);
    }
    // Sells: uint128 at [68..84] matches Transfer. Buys: that slot is quote-in; unpinned.
    let qty = if is_sell {
        U256::from_be_slice(&input[68..84])
    } else {
        U256::ZERO
    };
    named_exact(tx, token_a, token_b, is_sell, qty)
}

fn named_exact(
    tx: &FeedTx,
    token_a: Address,
    token_b: Address,
    is_sell: bool,
    qty: U256,
) -> Result<LeaderTrade, UnadaptedReason> {
    if is_quote(token_a) {
        return Err(UnadaptedReason::QuoteToken);
    }
    if !plausible_meme(token_a) {
        return Err(UnadaptedReason::TokenMismatch);
    }
    let hops = resolve_route(token_a, token_b);
    Ok(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.to,
        venue: VenueId::Vault,
        token: token_a,
        amount_in: if is_sell { qty } else { U256::ZERO },
        amount_out_min: if is_sell { U256::ZERO } else { qty },
        route: Route::Uniswap(hops),
        min_out_basis: MinOutBasis::AbsoluteFloor,
        is_sell,
        unknown_cmd: 0,
    })
}

pub fn usdg_to_stock_hop(stock: Address) -> Option<Hop> {
    if stock != AAPL {
        return None;
    }
    Some(Hop {
        command_type: 12,
        token_in: USDG,
        token_out: AAPL,
        fee: 1000,
        tick_spacing: 60,
        hooks: Address::ZERO,
        payer: AAPL_PAYER,
        pool_manager: Address::ZERO,
        execute_in_phase2: phase2_execute(12),
    })
}

pub fn resolve_route(token_a: Address, token_b: Address) -> Vec<Hop> {
    if token_b == USDG {
        return vec![live_hop(USDG, token_a)];
    }
    if token_b == WETH {
        return match usdg_to_stock_hop(WETH) {
            Some(prefix) => vec![prefix, live_hop(WETH, token_a)],
            None => vec![live_hop(USDG, token_a)],
        };
    }
    if STOCK_QUOTES.contains(&token_b) {
        return match usdg_to_stock_hop(token_b) {
            Some(prefix) => vec![prefix, live_hop(token_b, token_a)],
            None => vec![live_hop(USDG, token_a)],
        };
    }
    vec![live_hop(USDG, token_a)]
}

fn live_hop(quote: Address, token_a: Address) -> Hop {
    Hop {
        command_type: 2,
        token_in: quote,
        token_out: token_a,
        fee: 0,
        tick_spacing: 200,
        hooks: PONS_MEME_HOOK,
        payer: Address::ZERO,
        pool_manager: POOL_MANAGER,
        execute_in_phase2: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e492::E492Venue;
    use crate::e492::E492_ROUTER;
    use crate::index::WarmIndex;
    use crate::types::{EncodeCtx, FeedTx};
    use alloy::primitives::{address, Bytes, B256};
    use serde::Deserialize;

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    fn feed(to: Address, input: &[u8]) -> FeedTx {
        FeedTx {
            tx_hash: B256::repeat_byte(0x11),
            from: Address::repeat_byte(0xaa),
            to,
            value: U256::ZERO,
            input: Bytes::copy_from_slice(input),
        }
    }

    fn packed(flag: u8, token_a: Address, token_b: Address, hi: U256, lo: U256) -> Vec<u8> {
        let mut v = Vec::with_capacity(73);
        v.push(flag);
        v.extend_from_slice(token_a.as_slice());
        v.extend_from_slice(token_b.as_slice());
        let hi_b = hi.to_be_bytes::<32>();
        let lo_b = lo.to_be_bytes::<32>();
        v.extend_from_slice(&hi_b[16..]);
        v.extend_from_slice(&lo_b[16..]);
        v
    }

    #[derive(Deserialize)]
    struct Exp917f {
        file: String,
        #[serde(rename = "tokenA")]
        token_a: String,
        #[serde(rename = "tokenB")]
        token_b: String,
        is_sell: bool,
        meme_qty: String,
    }

    #[derive(Deserialize)]
    struct Exp2cb2 {
        file: String,
        token: String,
        is_sell: bool,
        #[serde(default)]
        quote_leg: String,
    }

    fn parse_addr(s: &str) -> Address {
        s.parse().unwrap()
    }

    #[test]
    fn claims_917f_any_selector_and_2cb2_only_pinned_sel() {
        let v = VaultVenue;
        let idx = WarmIndex::default();
        assert!(v.claims(VAULT_917F, [0, 0, 0, 0], &idx));
        assert!(v.claims(VAULT_917F, SEL_2CB2, &idx));
        assert!(v.claims(VAULT_2CB2, SEL_2CB2, &idx));
        assert!(!v.claims(VAULT_2CB2, [0x11, 0x22, 0x33, 0x44], &idx));
        assert!(!v.claims(E492_ROUTER, SEL_2CB2, &idx));
    }

    #[test]
    fn fixtures_917f_are_exact_with_token_a_and_side() {
        let rows: Vec<Exp917f> =
            serde_json::from_str(include_str!("../testdata/vault/917f_expected.json")).unwrap();
        let idx = WarmIndex::default();
        for row in rows {
            let bin: &[u8] = match row.file.as_str() {
                "917f_buy_1.bin" => include_bytes!("../testdata/vault/917f_buy_1.bin"),
                "917f_buy_2.bin" => include_bytes!("../testdata/vault/917f_buy_2.bin"),
                "917f_buy_3.bin" => include_bytes!("../testdata/vault/917f_buy_3.bin"),
                "917f_sell_1.bin" => include_bytes!("../testdata/vault/917f_sell_1.bin"),
                "917f_sell_2.bin" => include_bytes!("../testdata/vault/917f_sell_2.bin"),
                "917f_sell_3.bin" => include_bytes!("../testdata/vault/917f_sell_3.bin"),
                other => panic!("{other}"),
            };
            assert_eq!(bin.len(), 73);
            let tx = feed(VAULT_917F, bin);
            let Decoded::Exact(t) = VaultVenue.decode(&tx, &idx) else {
                panic!("{} not exact", row.file);
            };
            assert_eq!(t.leader, VAULT_917F);
            assert_eq!(t.venue, VenueId::Vault);
            assert_eq!(t.is_sell, row.is_sell);
            assert_eq!(t.token, parse_addr(&row.token_a));
            assert_eq!(t.min_out_basis, MinOutBasis::AbsoluteFloor);
            let qty: U256 = row.meme_qty.parse().unwrap();
            if row.is_sell {
                assert_eq!(t.amount_in, qty, "{}", row.file);
            } else {
                assert!(!t.amount_out_min.is_zero(), "{}", row.file);
            }
            let Route::Uniswap(hops) = &t.route else {
                panic!("uniswap");
            };
            assert_eq!(hops[0].token_in, USDG);
            assert_eq!(hops.last().unwrap().token_out, t.token);
            let _ = parse_addr(&row.token_b);
        }
    }

    #[test]
    fn nvda_as_token_a_is_quote_token() {
        let nvda = address!("d0601ce157db5bdc3162bbac2a2c8af5320d9eec");
        let bin = packed(1, nvda, Address::ZERO, U256::ZERO, U256::from(1));
        let tx = feed(VAULT_917F, &bin);
        assert!(matches!(
            VaultVenue.decode(&tx, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(VaultVenue.unadapted(&tx), Some(UnadaptedReason::QuoteToken));
    }

    #[test]
    fn fixtures_2cb2_token_and_side() {
        let rows: Vec<Exp2cb2> =
            serde_json::from_str(include_str!("../testdata/vault/2cb2_expected.json")).unwrap();
        let idx = WarmIndex::default();
        for row in rows {
            let bin: &[u8] = match row.file.as_str() {
                "2cb2_buy_1.bin" => include_bytes!("../testdata/vault/2cb2_buy_1.bin"),
                "2cb2_buy_2.bin" => include_bytes!("../testdata/vault/2cb2_buy_2.bin"),
                "2cb2_buy_3.bin" => include_bytes!("../testdata/vault/2cb2_buy_3.bin"),
                "2cb2_sell_1.bin" => include_bytes!("../testdata/vault/2cb2_sell_1.bin"),
                "2cb2_sell_2.bin" => include_bytes!("../testdata/vault/2cb2_sell_2.bin"),
                "2cb2_sell_3.bin" => include_bytes!("../testdata/vault/2cb2_sell_3.bin"),
                other => panic!("{other}"),
            };
            assert_eq!(bin.len(), 292);
            assert_eq!(&bin[..4], &SEL_2CB2);
            let tx = feed(VAULT_2CB2, bin);
            let Decoded::Exact(t) = VaultVenue.decode(&tx, &idx) else {
                panic!("{} not exact", row.file);
            };
            assert_eq!(t.leader, VAULT_2CB2);
            assert_eq!(t.token, parse_addr(&row.token));
            assert_eq!(t.is_sell, row.is_sell, "{}", row.file);
            if row.quote_leg == "USDG" {
                let Route::Uniswap(hops) = &t.route else {
                    panic!();
                };
                assert_eq!(hops.len(), 1);
                assert_eq!(hops[0].token_in, USDG);
            }
        }
    }

    #[test]
    fn two_cb2_garbage_is_unpinned() {
        let bin = include_bytes!("../testdata/vault/2cb2_garbage.bin");
        let tx = feed(VAULT_2CB2, bin);
        assert!(matches!(
            VaultVenue.decode(&tx, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(VaultVenue.unadapted(&tx), Some(UnadaptedReason::Unpinned));
    }

    #[test]
    fn vault_meme_only_is_one_hop_usdg() {
        let meme = address!("8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB");
        let hops = resolve_route(meme, Address::ZERO);
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].token_in, USDG);
        assert_eq!(hops[0].token_out, meme);
        assert_eq!(hops[0].hooks, PONS_MEME_HOOK);
        assert_eq!(hops[0].fee, 0);
        assert_eq!(hops[0].tick_spacing, 200);
        assert_eq!(hops[0].command_type, 2);
        assert_eq!(hops[0].pool_manager, POOL_MANAGER);
    }

    #[test]
    fn vault_token_b_aapl_is_two_hops() {
        let meme = address!("8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB");
        let hops = resolve_route(meme, AAPL);
        assert_eq!(hops.len(), 2);
        let pin = usdg_to_stock_hop(AAPL).unwrap();
        assert_eq!(hops[0].command_type, pin.command_type);
        assert_eq!(hops[0].token_in, USDG);
        assert_eq!(hops[0].token_out, AAPL);
        assert_eq!(hops[0].fee, pin.fee);
        assert_eq!(hops[0].tick_spacing, pin.tick_spacing);
        assert_eq!(hops[0].payer, pin.payer);
        assert_eq!(hops[1].token_in, AAPL);
        assert_eq!(hops[1].token_out, meme);
        assert_eq!(hops[0].token_out, hops[1].token_in);

        let ct12 = E492Venue.decode(
            &FeedTx {
                tx_hash: B256::ZERO,
                from: Address::repeat_byte(0xaa),
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_ct12.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(t) = ct12 else {
            panic!("ct12");
        };
        let Route::Uniswap(want) = &t.route else {
            panic!("uniswap");
        };
        assert_eq!(hops[0].command_type, want[0].command_type);
        assert_eq!(hops[0].token_in, want[0].token_in);
        assert_eq!(hops[0].token_out, want[0].token_out);
        assert_eq!(hops[0].fee, want[0].fee);
        assert_eq!(hops[0].tick_spacing, want[0].tick_spacing);
        assert_eq!(hops[0].payer, want[0].payer);
        assert_eq!(hops[0].hooks, want[0].hooks);
        assert_eq!(hops[0].pool_manager, want[0].pool_manager);
    }

    #[test]
    fn vault_encode_buy_is_not_not_funding_asset() {
        let meme = address!("8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB");
        let bin = packed(1, meme, Address::ZERO, U256::ZERO, U256::from(1_000));
        let tx = feed(VAULT_917F, &bin);
        let Decoded::Exact(t) = VaultVenue.decode(&tx, &WarmIndex::default()) else {
            panic!("exact");
        };
        VaultVenue
            .encode_buy(&t, U256::from(1_000_000u64), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn vault_nvda_token_a_still_unadapted() {
        let nvda = address!("d0601ce157db5bdc3162bbac2a2c8af5320d9eec");
        let bin = packed(1, nvda, Address::ZERO, U256::ZERO, U256::from(1));
        let tx = feed(VAULT_917F, &bin);
        assert_eq!(VaultVenue.unadapted(&tx), Some(UnadaptedReason::QuoteToken));
    }

    #[test]
    fn bad_917f_flag_is_unknown_op() {
        let meme = address!("8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB");
        let bin = packed(3, meme, Address::ZERO, U256::ZERO, U256::from(1));
        let tx = feed(VAULT_917F, &bin);
        assert!(matches!(
            VaultVenue.decode(&tx, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(VaultVenue.unadapted(&tx), Some(UnadaptedReason::UnknownOp));
    }
}
