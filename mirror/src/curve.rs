//! Pons v2 CPMM mark book. RPC-free. Seed off the fire path; apply Exact
//! Direct-frame Pons buys/sells onto already-seeded (or just-launched) tokens.
//!
//! GMGN-routed curve trades (router opcode 27 → swapper kind 3) move the same
//! curve, so they are applied too. A curve hop whose input is another hop's
//! output has no exact amount in calldata; that token is marked `stale` and the
//! sidecar quote (`mark.rs`) owns the mark until a seed replaces the reserves.
//! This book is the same-block accelerator, never the only mark.

use crate::gmgn::{GmgnVenue, GMGN_ROUTER};
use crate::index::WarmIndex;
use crate::pons::{PonsVenue, PONS_LAB};
use crate::types::{Decoded, ExitMode, FeedTx, LeaderTrade, Position, Route, TpRung, VenueId};
use crate::venue::Venue;
use alloy::primitives::{Address, U256};
use std::collections::HashMap;

const HOOK_FEE_BPS: u64 = 100;
const CURVE_FEE_BPS: u64 = 100;
const PHANTOM_QUOTE: u64 = 1_680_000_000_000_000_000;
const GRADUATION_THRESHOLD: u64 = 4_200_000_000_000_000_000;
const SUPPLY_TOKENS: u64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurveState {
    pub curve: Address,
    pub token: Address,
    pub quote_wei: U256,
    pub token_wei: U256,
    pub graduated: bool,
    /// A curve trade with an unknown input landed; reserves are behind chain.
    /// `mark_sell` answers `None` until a seed replaces the reserves.
    pub stale: bool,
}

#[derive(Debug, Default, Clone)]
pub struct CurveBook {
    by_token: HashMap<Address, CurveState>,
}

fn phantom() -> U256 {
    U256::from(PHANTOM_QUOTE)
}

fn graduation() -> U256 {
    U256::from(GRADUATION_THRESHOLD)
}

fn launch_supply() -> U256 {
    U256::from(SUPPLY_TOKENS) * U256::from(10).pow(U256::from(18))
}

fn fee_net(amount: U256) -> U256 {
    let after_hook = amount * U256::from(10_000u64 - HOOK_FEE_BPS) / U256::from(10_000u64);
    after_hook * U256::from(10_000u64 - CURVE_FEE_BPS) / U256::from(10_000u64)
}

fn cpmm_out(reserve_in: U256, reserve_out: U256, amount_in: U256) -> Option<U256> {
    if amount_in.is_zero() || reserve_out.is_zero() {
        return None;
    }
    let den = reserve_in.checked_add(amount_in)?;
    if den.is_zero() {
        return None;
    }
    Some(reserve_out.checked_mul(amount_in)? / den)
}

impl CurveBook {
    pub fn get(&self, token: Address) -> Option<&CurveState> {
        self.by_token.get(&token)
    }

    pub fn seed(&mut self, token: Address, quote_wei: U256, token_wei: U256) {
        self.seed_at(token, Address::ZERO, quote_wei, token_wei);
    }

    pub fn seed_at(&mut self, token: Address, curve: Address, quote_wei: U256, token_wei: U256) {
        if token.is_zero() {
            return;
        }
        self.by_token.insert(
            token,
            CurveState {
                curve,
                token,
                quote_wei,
                token_wei,
                graduated: quote_wei >= graduation(),
                stale: false,
            },
        );
    }

    /// Reserves for `token` are behind chain. Same-block mark stops until re-seeded.
    pub fn mark_stale(&mut self, token: Address) {
        if let Some(state) = self.by_token.get_mut(&token) {
            state.stale = true;
        }
    }

    pub fn apply_buy(&mut self, token: Address, quote_in: U256) {
        let Some(state) = self.by_token.get_mut(&token) else {
            return;
        };
        if state.graduated || quote_in.is_zero() {
            return;
        }
        let net = fee_net(quote_in);
        let virtual_quote = state.quote_wei.saturating_add(phantom());
        let Some(tokens_out) = cpmm_out(virtual_quote, state.token_wei, net) else {
            return;
        };
        state.quote_wei = state.quote_wei.saturating_add(net);
        state.token_wei = state.token_wei.saturating_sub(tokens_out);
        if state.quote_wei >= graduation() {
            state.graduated = true;
        }
    }

    pub fn apply_sell(&mut self, token: Address, token_in: U256) {
        let Some(state) = self.by_token.get_mut(&token) else {
            return;
        };
        if state.graduated || token_in.is_zero() {
            return;
        }
        let net = fee_net(token_in);
        let virtual_quote = state.quote_wei.saturating_add(phantom());
        let Some(quote_out) = cpmm_out(state.token_wei, virtual_quote, net) else {
            return;
        };
        let paid = quote_out.min(state.quote_wei);
        state.quote_wei = state.quote_wei.saturating_sub(paid);
        state.token_wei = state.token_wei.saturating_add(net);
    }

    pub fn mark_sell(&self, token: Address, token_in: U256) -> Option<U256> {
        let state = self.by_token.get(&token)?;
        if state.graduated || state.stale || token_in.is_zero() || state.token_wei.is_zero() {
            return None;
        }
        let net = fee_net(token_in);
        let virtual_quote = state.quote_wei.saturating_add(phantom());
        let out = cpmm_out(state.token_wei, virtual_quote, net)?;
        Some(out.min(state.quote_wei))
    }

    /// Decode `tx`; Exact Pons buy/sell on a seeded token updates reserves.
    /// A Pons lab launch auto-seeds at (0 quote, 1B supply) then applies the buy.
    /// GMGN-routed curve hops (opcode 27 → kind 3) apply too when the hop is
    /// hop 0, whose input is the router `amountIn`. Never RPC.
    pub fn observe_tx(&mut self, tx: &FeedTx, idx: &WarmIndex, pons: &PonsVenue) {
        if let Decoded::Exact(trade) = pons.decode(tx, idx) {
            if trade.venue == VenueId::Pons {
                if !self.by_token.contains_key(&trade.token) {
                    if tx.to != PONS_LAB {
                        return;
                    }
                    let curve = match trade.route {
                        Route::Direct { to, .. } => to,
                        _ => Address::ZERO,
                    };
                    self.seed_at(trade.token, curve, U256::ZERO, launch_supply());
                } else if let Some(state) = self.by_token.get_mut(&trade.token) {
                    if state.curve.is_zero() {
                        if let Route::Direct { to, .. } = trade.route {
                            state.curve = to;
                        }
                    }
                }
                if trade.is_sell {
                    self.apply_sell(trade.token, trade.amount_in);
                } else {
                    self.apply_buy(trade.token, trade.amount_in);
                }
                return;
            }
        }
        if tx.to == GMGN_ROUTER {
            if let Decoded::Exact(trade) = GmgnVenue.decode(tx, idx) {
                self.observe_router_trade(&trade);
            }
        }
    }

    /// Router trade touching the curve. Exact only when the curve hop is hop 0.
    /// Tokens this book does not know are ignored (nothing to update).
    fn observe_router_trade(&mut self, trade: &LeaderTrade) {
        let Route::Uniswap(hops) = &trade.route else {
            return;
        };
        let Some(at) = curve_hop_index(hops) else {
            return;
        };
        if !self.by_token.contains_key(&trade.token) {
            return;
        }
        if at != 0 {
            self.mark_stale(trade.token);
            return;
        }
        if trade.is_sell {
            self.apply_sell(trade.token, trade.amount_in);
        } else {
            self.apply_buy(trade.token, trade.amount_in);
        }
    }
}

/// Index of the Pons-curve hop (swapper kind 3) in a router route, if any.
pub fn curve_hop_index(hops: &[crate::types::Hop]) -> Option<usize> {
    hops.iter().position(|h| h.command_type == 3)
}

/// Which arm a dump is for. `None` when neither arm is hit.
pub fn lane_a_reason(pos: &Position, mark: U256) -> Option<&'static str> {
    if pos.mark_disarmed || pos.cost.is_zero() {
        return None;
    }
    let scale = U256::from(10_000u64);
    let mark_bps = mark.saturating_mul(scale);
    if let Some(tp) = pos.tp_bps {
        if mark_bps
            >= pos
                .cost
                .saturating_mul(scale.saturating_add(U256::from(tp)))
        {
            return Some("TakeProfit");
        }
    }
    if let Some(sl) = pos.sl_bps {
        if mark_bps
            <= pos
                .cost
                .saturating_mul(scale.saturating_sub(U256::from(sl)))
        {
            return Some("StopLoss");
        }
    }
    None
}

/// TP/SL dump predicate. Does not inspect venue, fill, or pending — caller gates those.
pub fn lane_a_should_dump(pos: &Position, mark: U256) -> bool {
    lane_a_reason(pos, mark).is_some()
}

/// Next unfired proportion rung, sized off the original bag and capped at what is left.
pub fn proportion_tp_sell(pos: &Position) -> Option<(TpRung, U256)> {
    let rung = *pos.tps.get(pos.tp_done as usize)?;
    if pos.amount.is_zero() || rung.sell_bps == 0 {
        return None;
    }
    let remaining = pos.amount.saturating_sub(pos.sold);
    if remaining.is_zero() {
        return None;
    }
    let mut amount = pos.amount.saturating_mul(U256::from(rung.sell_bps)) / U256::from(10_000u64);
    if amount.is_zero() {
        return None;
    }
    if amount > remaining {
        amount = remaining;
    }
    Some((rung, amount))
}

/// `mark` is the proceeds of selling `sell` tokens. Hit when that slice is at
/// least `cost × sell / amount × (1 + bps/10000)`.
pub fn proportion_tp_hit(pos: &Position, sell: U256, mark: U256) -> bool {
    let Some(rung) = pos.tps.get(pos.tp_done as usize).copied() else {
        return false;
    };
    if pos.cost.is_zero() || pos.amount.is_zero() || sell.is_zero() {
        return false;
    }
    let scale = U256::from(10_000u64);
    let left = mark.saturating_mul(pos.amount).saturating_mul(scale);
    let right = pos
        .cost
        .saturating_mul(sell)
        .saturating_mul(scale.saturating_add(U256::from(rung.bps)));
    left >= right
}

/// Quote a proportion bag only while a rung is still unfired and the row is idle.
pub fn proportion_tp_gate(p: &Position) -> bool {
    p.exit_mode == ExitMode::MirrorProportion
        && p.fill_known
        && !p.claimed
        && p.pending.is_none()
        && p.pending_exit.is_none()
        && !p.pending_tp
        && !p.mark_disarmed
        && !p.token.is_zero()
        && !p.cost.is_zero()
        && proportion_tp_sell(p).is_some()
}

/// Dashboard edits apply until the first rung posts. A fired ladder stays put.
pub fn refresh_unfired_tps(pos: &mut Position, tps: &[TpRung]) {
    if pos.exit_mode != ExitMode::MirrorProportion {
        return;
    }
    if pos.tp_done != 0 || pos.pending_tp || pos.pending.is_some() || pos.pending_exit.is_some() {
        return;
    }
    pos.tps = tps.to_vec();
}

pub fn lane_a_tp_min_out(mark: U256, exit_floor_bps: u32, fallback: U256) -> U256 {
    if exit_floor_bps == 0 {
        return fallback;
    }
    mark * U256::from(10_000u64.saturating_sub(exit_floor_bps as u64)) / U256::from(10_000u64)
}

/// Packed delay clock. `k == 0` / absent is today's same-burst (never "due" later).
pub fn delayed_packed_due(pos: &Position, height: u64) -> bool {
    let Some(k) = pos.sell_after_blocks else {
        return false;
    };
    if k == 0 {
        return false;
    }
    let Some(leader_block) = pos.leader_block else {
        return false;
    };
    height >= leader_block.saturating_add(k as u64)
}

pub fn delayed_packed_late_abort(pos: &Position) -> bool {
    pos.sell_after_blocks.unwrap_or(0) >= 1 && pos.entry_delta.unwrap_or(0) >= 2
}

pub fn delayed_packed_reason(pos: &Position, height: u64) -> Option<&'static str> {
    if pos.exit_mode != crate::types::ExitMode::Packed {
        return None;
    }
    if !pos.delayed_sell.as_ref().is_some_and(|s| !s.is_empty()) {
        return None;
    }
    if pos.claimed || pos.amount.saturating_sub(pos.sold).is_zero() {
        return None;
    }
    if delayed_packed_late_abort(pos) {
        return Some("LateAbort");
    }
    if delayed_packed_due(pos, height) {
        return Some("PackedDelay");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ExitMode, FeedTx, Route};
    use alloy::primitives::{Address, Bytes, B256, U256};

    fn token() -> Address {
        Address::repeat_byte(0x11)
    }

    fn mot_pos(cost: U256, tp: Option<u32>, sl: Option<u32>) -> Position {
        Position {
            token: token(),
            amount: U256::from(1),
            funding_asset: Address::ZERO,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::Pons,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorOrTimer,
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
            leader_block: Some(100),
            entry_delta: Some(1),
            hold_secs: 480,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost,
            tp_bps: tp,
            sl_bps: sl,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        }
    }

    #[test]
    fn mark_sell_hits_tp_at_30_percent_not_29() {
        let mut book = CurveBook::default();
        let t = token();
        let cost = U256::from(2_100_000_000_000_000u64);
        book.seed(t, U256::ZERO, launch_supply());
        book.apply_buy(t, cost);
        let bag = launch_supply() - book.get(t).unwrap().token_wei;
        let step = U256::from(10_000_000_000_000_000u64);
        for _ in 0..28 {
            book.apply_buy(t, step);
        }
        let under = book.mark_sell(t, bag).unwrap();
        assert!(
            under * U256::from(10_000u64) < cost * U256::from(13_000u64),
            "28 extra 0.01 ETH buys must stay under +30% ({under} vs cost {cost})"
        );
        assert!(
            under * U256::from(10_000u64) >= cost * U256::from(12_900u64),
            "that state is already through +29%"
        );
        book.apply_buy(t, step);
        let over = book.mark_sell(t, bag).unwrap();
        assert!(
            over * U256::from(10_000u64) >= cost * U256::from(13_000u64),
            "29th 0.01 ETH buy must clear +30% ({over})"
        );
    }

    #[test]
    fn apply_buy_then_sell_round_trips_within_fees() {
        let mut book = CurveBook::default();
        let t = token();
        let quote_in = U256::from(10).pow(U256::from(18));
        book.seed(t, U256::ZERO, launch_supply());
        book.apply_buy(t, quote_in);
        let after_buy = book.get(t).unwrap().quote_wei;
        let bag = launch_supply() - book.get(t).unwrap().token_wei;
        assert!(!bag.is_zero());
        let marked = book.mark_sell(t, bag).unwrap();
        book.apply_sell(t, bag);
        let after_sell = book.get(t).unwrap().quote_wei;
        let recovered = after_buy - after_sell;
        assert_eq!(recovered, marked);
        assert!(recovered < quote_in, "fees are not an exact inverse");
        assert!(recovered * U256::from(100u64) > quote_in * U256::from(90u64));
    }

    #[test]
    fn graduation_disarms_mark() {
        let mut book = CurveBook::default();
        let t = token();
        book.seed(
            t,
            U256::from(4_190_000_000_000_000_000u64),
            U256::from(5u64) * U256::from(10).pow(U256::from(26)),
        );
        book.apply_buy(t, U256::from(20_000_000_000_000_000u64));
        assert!(book.get(t).unwrap().graduated);
        assert!(book
            .mark_sell(t, U256::from(10).pow(U256::from(24)))
            .is_none());
    }

    #[test]
    fn lane_a_dump_at_1_30x_not_1_29x() {
        let pos = mot_pos(U256::from(1000u64), Some(3000), None);
        assert!(!lane_a_should_dump(&pos, U256::from(1289u64)));
        assert!(!lane_a_should_dump(&pos, U256::from(1299u64)));
        assert!(lane_a_should_dump(&pos, U256::from(1300u64)));
        assert!(lane_a_should_dump(&pos, U256::from(1301u64)));
    }

    #[test]
    fn lane_a_dump_at_half_cost() {
        let pos = mot_pos(U256::from(1000u64), None, Some(5000));
        assert!(!lane_a_should_dump(&pos, U256::from(501u64)));
        assert!(lane_a_should_dump(&pos, U256::from(500u64)));
        assert!(lane_a_should_dump(&pos, U256::from(499u64)));
    }

    #[test]
    fn lane_a_no_dump_when_tp_bps_none() {
        let pos = mot_pos(U256::from(1000u64), None, None);
        assert!(!lane_a_should_dump(&pos, U256::from(5000u64)));
        assert!(!lane_a_should_dump(&pos, U256::from(1u64)));
    }

    #[test]
    fn lane_a_no_dump_when_disarmed() {
        let mut pos = mot_pos(U256::from(1000u64), Some(3000), Some(5000));
        pos.mark_disarmed = true;
        assert!(!lane_a_should_dump(&pos, U256::from(2000u64)));
        assert!(!lane_a_should_dump(&pos, U256::from(1u64)));
    }

    #[test]
    fn delayed_packed_due_at_leader_plus_k_not_plus_one() {
        let mut pos = mot_pos(U256::from(1u64), None, None);
        pos.exit_mode = ExitMode::Packed;
        pos.sell_after_blocks = Some(2);
        pos.leader_block = Some(50);
        assert!(!delayed_packed_due(&pos, 51));
        assert!(delayed_packed_due(&pos, 52));
        assert!(delayed_packed_due(&pos, 53));
        pos.sell_after_blocks = None;
        assert!(!delayed_packed_due(&pos, 99));
        pos.sell_after_blocks = Some(0);
        assert!(!delayed_packed_due(&pos, 99));
    }

    #[test]
    fn delayed_packed_late_abort_on_entry_delta_two() {
        let mut pos = mot_pos(U256::from(1u64), None, None);
        pos.sell_after_blocks = Some(2);
        pos.entry_delta = Some(1);
        assert!(!delayed_packed_late_abort(&pos));
        pos.entry_delta = Some(2);
        assert!(delayed_packed_late_abort(&pos));
        pos.sell_after_blocks = None;
        assert!(!delayed_packed_late_abort(&pos));
    }

    #[test]
    fn delayed_packed_reason_ignores_router_and_waits_for_clock() {
        let mut pos = mot_pos(U256::from(1u64), None, None);
        pos.exit_mode = ExitMode::Packed;
        pos.sell_after_blocks = Some(2);
        pos.leader_block = Some(10);
        pos.delayed_sell = Some(vec![1, 2, 3]);
        pos.claimed = false;
        assert_eq!(delayed_packed_reason(&pos, 11), None);
        assert_eq!(delayed_packed_reason(&pos, 12), Some("PackedDelay"));
        pos.entry_delta = Some(2);
        assert_eq!(delayed_packed_reason(&pos, 11), Some("LateAbort"));
    }

    fn gmgn_tx(cmds: &[(u8, Address, Address)], amount_in: U256, value: U256) -> FeedTx {
        use crate::gmgn::{swapCall, SwapCommand};
        use alloy::sol_types::SolCall;
        let commands = cmds
            .iter()
            .map(|(ct, a, b)| SwapCommand {
                commandType: *ct,
                currency0: *a,
                currency1: *b,
                payer: Address::repeat_byte(0x99),
                fee: 0u32.try_into().unwrap(),
                tickSpacing: 0i32.try_into().unwrap(),
                hooks: Address::ZERO,
                hookData: Default::default(),
                poolManager: Address::ZERO,
                salt: Default::default(),
            })
            .collect();
        FeedTx {
            tx_hash: B256::repeat_byte(0x33),
            from: Address::repeat_byte(0xaa),
            to: crate::gmgn::GMGN_ROUTER,
            value,
            input: Bytes::from(
                swapCall {
                    commands,
                    recipient: Address::repeat_byte(0x77),
                    amountIn: amount_in,
                    amountOutMin: U256::ZERO,
                    deadline: U256::from(u64::MAX),
                }
                .abi_encode(),
            ),
        }
    }

    #[test]
    fn gmgn_ct27_single_hop_buy_moves_the_curve_like_a_direct_buy() {
        let t = token();
        let quote_in = U256::from(500_000_000_000_000_000u64);
        let mut direct = CurveBook::default();
        direct.seed(t, U256::ZERO, launch_supply());
        direct.apply_buy(t, quote_in);

        let mut via_router = CurveBook::default();
        via_router.seed(t, U256::ZERO, launch_supply());
        let tx = gmgn_tx(&[(27, Address::ZERO, t)], quote_in, quote_in);
        via_router.observe_tx(&tx, &crate::index::WarmIndex::default(), &PonsVenue);

        assert_eq!(via_router.get(t), direct.get(t));
        assert!(!via_router.get(t).unwrap().stale);
        let bag = launch_supply() - via_router.get(t).unwrap().token_wei;
        assert_eq!(via_router.mark_sell(t, bag), direct.mark_sell(t, bag));
    }

    #[test]
    fn gmgn_ct27_single_hop_sell_moves_the_curve() {
        let t = token();
        let mut book = CurveBook::default();
        book.seed(t, U256::ZERO, launch_supply());
        book.apply_buy(t, U256::from(10).pow(U256::from(18)));
        let bag = launch_supply() - book.get(t).unwrap().token_wei;
        let before = book.get(t).unwrap().quote_wei;
        let tx = gmgn_tx(&[(27, t, Address::ZERO)], bag, U256::ZERO);
        book.observe_tx(&tx, &crate::index::WarmIndex::default(), &PonsVenue);
        let after = book.get(t).unwrap().quote_wei;
        assert!(after < before, "sell drains quote");
        assert!(!book.get(t).unwrap().stale);
    }

    #[test]
    fn gmgn_curve_hop_after_another_hop_marks_stale_until_seed() {
        let t = token();
        let weth = crate::types::WETH;
        let mut book = CurveBook::default();
        book.seed(t, U256::ZERO, launch_supply());
        book.apply_buy(t, U256::from(10).pow(U256::from(18)));
        let bag = launch_supply() - book.get(t).unwrap().token_wei;
        assert!(book.mark_sell(t, bag).is_some());
        let tx = gmgn_tx(
            &[(1, weth, Address::ZERO), (27, Address::ZERO, t)],
            U256::from(7),
            U256::from(7),
        );
        book.observe_tx(&tx, &crate::index::WarmIndex::default(), &PonsVenue);
        assert!(book.get(t).unwrap().stale);
        assert!(book.mark_sell(t, bag).is_none(), "stale book never marks");
        book.seed(t, U256::from(10).pow(U256::from(18)), launch_supply() - bag);
        assert!(!book.get(t).unwrap().stale);
        assert!(book.mark_sell(t, bag).is_some());
    }

    #[test]
    fn gmgn_pool_only_route_does_not_touch_the_curve_book() {
        let t = token();
        let mut book = CurveBook::default();
        book.seed(t, U256::ZERO, launch_supply());
        book.apply_buy(t, U256::from(10).pow(U256::from(18)));
        let before = *book.get(t).unwrap();
        let tx = gmgn_tx(&[(2, Address::ZERO, t)], U256::from(5), U256::from(5));
        book.observe_tx(&tx, &crate::index::WarmIndex::default(), &PonsVenue);
        assert_eq!(*book.get(t).unwrap(), before);
        assert!(!book.get(t).unwrap().stale);
    }

    #[test]
    fn gmgn_ct27_on_unknown_token_is_ignored() {
        let mut book = CurveBook::default();
        let tx = gmgn_tx(
            &[(27, Address::ZERO, token())],
            U256::from(5),
            U256::from(5),
        );
        book.observe_tx(&tx, &crate::index::WarmIndex::default(), &PonsVenue);
        assert!(book.get(token()).is_none());
    }

    #[test]
    fn lane_a_reason_labels_the_arm() {
        let pos = mot_pos(U256::from(1000u64), Some(3000), Some(5000));
        assert_eq!(lane_a_reason(&pos, U256::from(1300u64)), Some("TakeProfit"));
        assert_eq!(lane_a_reason(&pos, U256::from(500u64)), Some("StopLoss"));
        assert_eq!(lane_a_reason(&pos, U256::from(1000u64)), None);
    }

    #[test]
    fn router_buy_of_same_token_is_early_not_block_clock() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::repeat_byte(0xaa),
            to: crate::gmgn::GMGN_ROUTER,
            value: U256::from(250_000_000_000_000_000u64),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/gmgn_yoda.bin")),
        };
        let token = crate::gmgn::router_buy_token(&tx, &crate::index::WarmIndex::default())
            .expect("gmgn yoda buy");
        let mut pos = mot_pos(U256::from(1u64), None, None);
        pos.exit_mode = ExitMode::Packed;
        pos.token = token;
        pos.sell_after_blocks = Some(2);
        pos.leader_block = Some(10);
        assert!(!delayed_packed_due(&pos, 11), "N+1 is not due yet");
        assert!(delayed_packed_due(&pos, 12));
        assert_eq!(
            crate::gmgn::router_buy_token(&tx, &crate::index::WarmIndex::default()),
            Some(token)
        );
        let mut not_router = tx.clone();
        not_router.to = Address::repeat_byte(0x11);
        assert!(
            crate::gmgn::router_buy_token(&not_router, &crate::index::WarmIndex::default())
                .is_none()
        );
    }

    fn proportion_bag(sold: u64, done: u32) -> Position {
        let mut p = mot_pos(U256::from(1000u64), None, None);
        p.exit_mode = ExitMode::MirrorProportion;
        p.amount = U256::from(1000u64);
        p.sold = U256::from(sold);
        p.fill_known = true;
        p.tp_done = done;
        p.tps = vec![
            crate::types::TpRung {
                bps: 5000,
                sell_bps: 2500,
            },
            crate::types::TpRung {
                bps: 10_000,
                sell_bps: 2500,
            },
        ];
        p
    }

    #[test]
    fn proportion_tp_sells_a_quarter_and_hits_at_plus_50() {
        let p = proportion_bag(0, 0);
        let (_, amount) = proportion_tp_sell(&p).unwrap();
        assert_eq!(amount, U256::from(250u64));
        assert!(!proportion_tp_hit(&p, amount, U256::from(374u64)));
        assert!(proportion_tp_hit(&p, amount, U256::from(375u64)));
        assert!(proportion_tp_gate(&p));
    }

    #[test]
    fn proportion_tp_second_rung_waits_and_caps_at_remaining() {
        let p = proportion_bag(250, 1);
        let (rung, amount) = proportion_tp_sell(&p).unwrap();
        assert_eq!(rung.bps, 10_000);
        assert_eq!(amount, U256::from(250u64));
        let mut thin = proportion_bag(950, 1);
        let (_, amount) = proportion_tp_sell(&thin).unwrap();
        assert_eq!(amount, U256::from(50u64));
        thin.pending = Some(crate::types::Fraction {
            num: U256::from(1u64),
            den: U256::from(1u64),
        });
        assert!(!proportion_tp_gate(&thin));
    }

    #[test]
    fn refresh_unfired_tps_stops_after_a_rung_posts() {
        let mut p = proportion_bag(0, 0);
        let next = [crate::types::TpRung {
            bps: 8000,
            sell_bps: 5000,
        }];
        refresh_unfired_tps(&mut p, &next);
        assert_eq!(p.tps, next);
        p.tp_done = 1;
        p.tps = proportion_bag(0, 0).tps;
        refresh_unfired_tps(&mut p, &next);
        assert_eq!(p.tps.len(), 2);
    }
}
