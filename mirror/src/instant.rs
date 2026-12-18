use crate::create2::v3_pool;
use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::types::{
    is_funding_asset, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop, LeaderTrade, MinOutBasis,
    Position, Route, VenueId,
};
use crate::venue::Venue;
use alloy::primitives::{address, Address, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};

pub const CAF681: Address = address!("caf681a66d020601342297493863e78c959e5cb2");
pub const SWAP_ROUTER_56B2: Address = address!("56b2e2ee0487223663b458cf3492bccbe04536f2");
pub const EIS: [u8; 4] = [0x04, 0xe4, 0x5a, 0xaf];
pub const EIS_DEADLINE: [u8; 4] = [0x41, 0x4b, 0xf3, 0x89];
pub const MULTICALL: [u8; 4] = [0xac, 0x96, 0x50, 0xd8];
pub const LAUNCH_TOKEN: [u8; 4] = [0x68, 0x63, 0x99, 0xcb];
pub const LAUNCH: [u8; 4] = [0x75, 0x15, 0x4d, 0x70];

sol! {
    struct EisNoDeadline {
        address tokenIn;
        address tokenOut;
        uint24 fee;
        address recipient;
        uint256 amountIn;
        uint256 amountOutMinimum;
        uint160 sqrtPriceLimitX96;
    }
    struct EisDeadline {
        address tokenIn;
        address tokenOut;
        uint24 fee;
        address recipient;
        uint256 deadline;
        uint256 amountIn;
        uint256 amountOutMinimum;
        uint160 sqrtPriceLimitX96;
    }
    function multicall(bytes[] data) external payable;
}

fn decode_eis(input: &[u8]) -> Option<(Address, Address, u32, U256, U256)> {
    let sel = input.get(..4)?;
    if sel == EIS {
        let p = EisNoDeadline::abi_decode_params(&input[4..], false).ok()?;
        Some((
            p.tokenIn,
            p.tokenOut,
            p.fee.to::<u32>(),
            p.amountIn,
            p.amountOutMinimum,
        ))
    } else if sel == EIS_DEADLINE {
        let p = EisDeadline::abi_decode_params(&input[4..], false).ok()?;
        Some((
            p.tokenIn,
            p.tokenOut,
            p.fee.to::<u32>(),
            p.amountIn,
            p.amountOutMinimum,
        ))
    } else {
        None
    }
}

fn v3_hop(token_in: Address, token_out: Address, fee: u32) -> Hop {
    Hop {
        command_type: 1,
        token_in,
        token_out,
        fee,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: v3_pool(token_in, token_out, fee),
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    }
}

fn trade_from_eis(
    tx: &FeedTx,
    token_in: Address,
    token_out: Address,
    fee: u32,
    amount_in: U256,
    amount_out_min: U256,
) -> Option<LeaderTrade> {
    let size = if amount_in.is_zero() && !tx.value.is_zero() {
        tx.value
    } else {
        amount_in
    };
    let is_sell = !(tx.value > U256::ZERO || is_funding_asset(token_in));
    let token = if is_sell { token_in } else { token_out };
    if is_funding_asset(token_in) && is_funding_asset(token_out) {
        return None;
    }
    if !is_funding_asset(token_in) && !is_funding_asset(token_out) {
        return None;
    }
    Some(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::Instant,
        token,
        amount_in: size,
        amount_out_min,
        min_out_basis: if amount_out_min.is_zero() {
            MinOutBasis::AbsoluteFloor
        } else {
            MinOutBasis::Implied
        },
        route: Route::Uniswap(vec![v3_hop(token_in, token_out, fee)]),
        is_sell,
        unknown_cmd: 0,
    })
}

fn decode_one_eis(tx: &FeedTx, input: &[u8]) -> Option<LeaderTrade> {
    let (token_in, token_out, fee, amount_in, amount_out_min) = decode_eis(input)?;
    trade_from_eis(tx, token_in, token_out, fee, amount_in, amount_out_min)
}

fn decode_claimed(tx: &FeedTx) -> Vec<Decoded> {
    let sel = tx.selector();
    if sel == EIS || sel == EIS_DEADLINE {
        return match decode_one_eis(tx, &tx.input) {
            Some(t) => vec![Decoded::Exact(t)],
            None => vec![Decoded::None],
        };
    }
    if sel == MULTICALL {
        let Ok(call) = multicallCall::abi_decode(&tx.input, false) else {
            return vec![Decoded::None];
        };
        let mut out = Vec::new();
        for inner in call.data {
            let bytes: &[u8] = inner.as_ref();
            if let Some(t) = decode_one_eis(tx, bytes) {
                out.push(Decoded::Exact(t));
            }
        }
        if out.is_empty() {
            vec![Decoded::None]
        } else {
            out
        }
    } else {
        vec![Decoded::None]
    }
}

pub struct InstantVenue;

impl Venue for InstantVenue {
    fn id(&self) -> VenueId {
        VenueId::Instant
    }
    fn claims(&self, to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        to == CAF681 && matches!(selector, s if s == EIS || s == EIS_DEADLINE || s == MULTICALL)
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
        decode_claimed(tx)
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
    use crate::index::WarmIndex;
    use crate::types::{is_funding_asset, EncodeCtx, Route};
    use alloy::primitives::{address, Bytes, B256};

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    #[test]
    fn instant_547dd6_eis_buy_is_exact() {
        let raw = include_bytes!("../testdata/instant_547dd6_caf_eis.bin");
        let feed = FeedTx {
            tx_hash: B256::repeat_byte(0x04),
            from: address!("547dd6e4b0296446837d15776e1d9318ba20824f"),
            to: CAF681,
            value: U256::from(160_000_000_000_000_000u128),
            input: Bytes::copy_from_slice(raw),
        };
        assert!(InstantVenue.claims(feed.to, feed.selector(), &WarmIndex::default()));
        let Decoded::Exact(t) = InstantVenue.decode(&feed, &WarmIndex::default()) else {
            panic!("exact");
        };
        assert_eq!(t.venue, VenueId::Instant);
        assert!(!t.is_sell);
        assert_eq!(
            t.token,
            address!("8ec17c059f250a5c19566c3fc56ee13a343dd283")
        );
        assert_eq!(t.amount_in, U256::from(160_000_000_000_000_000u128));
        let Route::Uniswap(hops) = &t.route else {
            panic!("uniswap hops");
        };
        assert_eq!(hops.len(), 1);
        assert!(is_funding_asset(hops[0].token_in));
        assert_eq!(hops[0].fee, 10_000);
        assert!(InstantVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .is_ok());
    }

    #[test]
    fn instant_547dd6_multicall_is_exact() {
        let raw = include_bytes!("../testdata/instant_547dd6_caf_multicall.bin");
        let feed = FeedTx {
            tx_hash: B256::repeat_byte(0xac),
            from: address!("547dd6e4b0296446837d15776e1d9318ba20824f"),
            to: CAF681,
            value: U256::ZERO,
            input: Bytes::copy_from_slice(raw),
        };
        assert!(InstantVenue.claims(feed.to, feed.selector(), &WarmIndex::default()));
        let all = InstantVenue.decode_all(&feed, &WarmIndex::default());
        let trades: Vec<_> = all
            .into_iter()
            .filter_map(|d| match d {
                Decoded::Exact(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(trades.len(), 1, "one inner EIS; unwrap ignored");
        let t = &trades[0];
        assert_eq!(t.venue, VenueId::Instant);
        assert!(t.is_sell);
        assert_eq!(
            t.token,
            address!("dab0e8ce3b999d16898709a6dfc44c953bfc43b1")
        );
        let Route::Uniswap(hops) = &t.route else {
            panic!("uniswap hops");
        };
        let buy_hops: Vec<_> = hops
            .iter()
            .rev()
            .map(|h| crate::types::Hop {
                token_in: h.token_out,
                token_out: h.token_in,
                ..h.clone()
            })
            .collect();
        let p = Position {
            token: t.token,
            amount: U256::from(10),
            funding_asset: buy_hops[0].token_in,
            route: Route::Uniswap(buy_hops),
            venue: VenueId::Instant,
            leader: feed.from,
            exit_mode: Default::default(),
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
        assert!(InstantVenue
            .encode_sell(&p, U256::from(10), U256::from(1), &ctx())
            .is_ok());
    }
}
