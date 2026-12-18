use alloy::primitives::U256;

use crate::inventory::LeaderInventory;
use crate::proportion::{size_slice, SizeOutcome};
use crate::types::{Decoded, ExitMode, Fraction, LeaderTrade, Position};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitAction {
    Ignore,
    Dump,
    PendingDump,
    Slice(SizeOutcome),
    PendingFraction(Fraction),
    ComposeFraction(Fraction),
    EnqueueTier2,
    ManualCatchup,
}

pub fn decide_exit(
    decoded: &Decoded,
    pos: &Position,
    inv: Option<&LeaderInventory>,
    catchup: bool,
    slippage_bps: u32,
    absolute_floor: U256,
    exit_floor: U256,
    exit_floor_bps: u32,
) -> ExitAction {
    let trade = match decoded {
        Decoded::None => return ExitAction::Ignore,
        Decoded::Exact(t) | Decoded::Partial(t) => t,
    };

    if trade.leader != pos.leader || trade.token != pos.token {
        return ExitAction::Ignore;
    }

    if pos.exit_mode.ignores_leader_sells() {
        return ExitAction::Ignore;
    }

    if matches!(decoded, Decoded::Exact(_)) && !trade.is_sell {
        return ExitAction::Ignore;
    }

    if catchup {
        return ExitAction::ManualCatchup;
    }

    if matches!(decoded, Decoded::Partial(_)) {
        return ExitAction::EnqueueTier2;
    }

    if !trade.is_sell {
        return ExitAction::Ignore;
    }

    match pos.exit_mode {
        ExitMode::Timer | ExitMode::Packed => ExitAction::Ignore,
        ExitMode::MirrorSell | ExitMode::MirrorOrTimer => {
            if pos.claimed {
                ExitAction::Ignore
            } else if !pos.fill_known {
                ExitAction::PendingDump
            } else {
                ExitAction::Dump
            }
        }
        ExitMode::MirrorProportion => {
            // amount==0 before MarkFill means "not counted yet", not "flat".
            // Only Ignore a closed bag once the fill is known.
            if pos.fill_known
                && pos.amount.saturating_sub(pos.sold).is_zero()
                && pos.carry.is_zero()
                && !pos.fills_pending()
            {
                return ExitAction::Ignore;
            }

            if !pos.fill_known {
                let den = inv
                    .map(|i| i.received.saturating_sub(i.sold))
                    .filter(|d| !d.is_zero())
                    .unwrap_or(U256::from(1));
                let f = Fraction {
                    num: trade.amount_in,
                    den,
                };
                if pos.pending.is_some() {
                    ExitAction::ComposeFraction(f)
                } else {
                    ExitAction::PendingFraction(f)
                }
            } else {
                let default_inv = LeaderInventory {
                    received: U256::ZERO,
                    sold: U256::ZERO,
                    receipt_resolved: false,
                    needs_raise: false,
                };
                let inv_ref = inv.unwrap_or(&default_inv);
                ExitAction::Slice(size_slice(
                    trade,
                    pos,
                    inv_ref,
                    slippage_bps,
                    absolute_floor,
                    exit_floor,
                    exit_floor_bps,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MinOutBasis, Route, VenueId, USDG};
    use alloy::primitives::{Address, B256, U256};

    const LEADER: Address = Address::repeat_byte(0xaa);
    const OTHER: Address = Address::repeat_byte(0xbb);
    const TOKEN: Address = Address::repeat_byte(0x11);

    fn base_pos(exit_mode: ExitMode) -> Position {
        Position {
            token: TOKEN,
            amount: U256::from(100),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: LEADER,
            exit_mode,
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

    fn trade(is_sell: bool, amount_in: u64) -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: LEADER,
            venue: VenueId::E492,
            token: TOKEN,
            amount_in: U256::from(amount_in),
            amount_out_min: U256::from(1),
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            min_out_basis: MinOutBasis::Implied,
            is_sell,
            unknown_cmd: 0,
        }
    }

    fn inv(received: u64, sold: u64) -> LeaderInventory {
        LeaderInventory {
            received: U256::from(received),
            sold: U256::from(sold),
            receipt_resolved: true,
            needs_raise: false,
        }
    }

    fn decide(
        decoded: &Decoded,
        pos: &Position,
        inv: Option<&LeaderInventory>,
        catchup: bool,
    ) -> ExitAction {
        decide_exit(decoded, pos, inv, catchup, 0, U256::from(1), U256::ZERO, 0)
    }

    #[test]
    fn timer_never_trips() {
        let pos = base_pos(ExitMode::Timer);
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, false),
            ExitAction::Ignore
        );
    }

    #[test]
    fn packed_leader_sell_is_ignore() {
        let pos = base_pos(ExitMode::Packed);
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, false),
            ExitAction::Ignore
        );
    }

    #[test]
    fn other_leader_ignored() {
        let pos = base_pos(ExitMode::MirrorSell);
        let mut t = trade(true, 50);
        t.leader = OTHER;
        assert_eq!(
            decide(&Decoded::Exact(t), &pos, None, false),
            ExitAction::Ignore
        );
    }

    #[test]
    fn mirror_sell_dumps_when_fill_known() {
        let pos = base_pos(ExitMode::MirrorSell);
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, false),
            ExitAction::Dump
        );
    }

    #[test]
    fn mirror_sell_pending_when_fill_unknown() {
        let mut pos = base_pos(ExitMode::MirrorSell);
        pos.fill_known = false;
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, false),
            ExitAction::PendingDump
        );
    }

    #[test]
    fn mirror_sell_second_sell_ignored() {
        let mut pos = base_pos(ExitMode::MirrorSell);
        pos.claimed = true;
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, false),
            ExitAction::Ignore
        );
    }

    #[test]
    fn mirror_or_timer_dumps_when_fill_known() {
        let pos = base_pos(ExitMode::MirrorOrTimer);
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, false),
            ExitAction::Dump
        );
    }

    #[test]
    fn mirror_or_timer_pending_when_fill_unknown() {
        let mut pos = base_pos(ExitMode::MirrorOrTimer);
        pos.fill_known = false;
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, false),
            ExitAction::PendingDump
        );
    }

    #[test]
    fn mirror_or_timer_second_sell_ignored() {
        let mut pos = base_pos(ExitMode::MirrorOrTimer);
        pos.claimed = true;
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, false),
            ExitAction::Ignore
        );
    }

    #[test]
    fn mirror_proportion_slices_when_fill_known() {
        let pos = base_pos(ExitMode::MirrorProportion);
        let action = decide(
            &Decoded::Exact(trade(true, 20)),
            &pos,
            Some(&inv(100, 0)),
            false,
        );
        match action {
            ExitAction::Slice(SizeOutcome::Send { slice, .. }) => {
                assert_eq!(slice, U256::from(20));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mirror_proportion_unfilled_zero_amount_is_pending_not_ignore() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        pos.amount = U256::ZERO;
        pos.fill_known = false;
        let action = decide(
            &Decoded::Exact(trade(true, 20)),
            &pos,
            Some(&inv(100, 0)),
            false,
        );
        match action {
            ExitAction::PendingFraction(f) => {
                assert_eq!(f.num, U256::from(20));
                assert_eq!(f.den, U256::from(100));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mirror_proportion_known_zero_amount_is_ignore() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        pos.amount = U256::ZERO;
        pos.fill_known = true;
        assert_eq!(
            decide(
                &Decoded::Exact(trade(true, 20)),
                &pos,
                Some(&inv(100, 0)),
                false
            ),
            ExitAction::Ignore
        );
    }

    #[test]
    fn mirror_proportion_zero_remaining_with_pending_fill_is_not_ignore() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        pos.amount = U256::from(10);
        pos.sold = U256::from(10);
        pos.fill_known = true;
        pos.pending_fills.push(B256::repeat_byte(0xcd));
        let action = decide(
            &Decoded::Exact(trade(true, 20)),
            &pos,
            Some(&inv(100, 0)),
            false,
        );
        assert_ne!(action, ExitAction::Ignore);
    }

    #[test]
    fn mirror_proportion_pending_fraction() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        pos.fill_known = false;
        let action = decide(
            &Decoded::Exact(trade(true, 20)),
            &pos,
            Some(&inv(100, 0)),
            false,
        );
        match action {
            ExitAction::PendingFraction(f) => {
                assert_eq!(f.num, U256::from(20));
                assert_eq!(f.den, U256::from(100));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mirror_proportion_compose_when_already_pending() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        pos.fill_known = false;
        pos.pending = Some(Fraction {
            num: U256::from(10),
            den: U256::from(100),
        });
        let action = decide(
            &Decoded::Exact(trade(true, 20)),
            &pos,
            Some(&inv(100, 0)),
            false,
        );
        match action {
            ExitAction::ComposeFraction(f) => {
                assert_eq!(f.num, U256::from(20));
                assert_eq!(f.den, U256::from(100));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mirror_proportion_closed_position_ignored() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        pos.sold = pos.amount;
        assert_eq!(
            decide(
                &Decoded::Exact(trade(true, 20)),
                &pos,
                Some(&inv(100, 0)),
                false
            ),
            ExitAction::Ignore
        );
    }

    #[test]
    fn mirror_proportion_zero_their_remaining_is_carry_not_dump() {
        let pos = base_pos(ExitMode::MirrorProportion);
        let action = decide(
            &Decoded::Exact(trade(true, 50)),
            &pos,
            Some(&inv(50, 50)),
            false,
        );
        match action {
            ExitAction::Slice(SizeOutcome::Carry { new_carry }) => {
                assert_eq!(new_carry, U256::ZERO);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn partial_enqueues_tier2_not_dump() {
        let pos = base_pos(ExitMode::MirrorSell);
        assert_eq!(
            decide(&Decoded::Partial(trade(true, 50)), &pos, None, false),
            ExitAction::EnqueueTier2
        );
    }

    #[test]
    fn catchup_exact_sell_is_manual_not_dump() {
        let pos = base_pos(ExitMode::MirrorSell);
        assert_eq!(
            decide(&Decoded::Exact(trade(true, 50)), &pos, None, true),
            ExitAction::ManualCatchup
        );
    }

    #[test]
    fn catchup_exact_buy_is_ignore_not_manual() {
        let pos = base_pos(ExitMode::MirrorSell);
        assert_eq!(
            decide(&Decoded::Exact(trade(false, 50)), &pos, None, true),
            ExitAction::Ignore
        );
    }

    #[test]
    fn catchup_partial_is_manual_not_tier2() {
        let pos = base_pos(ExitMode::MirrorSell);
        assert_eq!(
            decide(&Decoded::Partial(trade(true, 50)), &pos, None, true),
            ExitAction::ManualCatchup
        );
    }

    #[test]
    fn exact_buy_ignored() {
        let pos = base_pos(ExitMode::MirrorSell);
        assert_eq!(
            decide(&Decoded::Exact(trade(false, 50)), &pos, None, false),
            ExitAction::Ignore
        );
    }

    #[test]
    fn decoded_none_ignored() {
        let pos = base_pos(ExitMode::MirrorSell);
        assert_eq!(
            decide(&Decoded::None, &pos, None, false),
            ExitAction::Ignore
        );
    }
}
