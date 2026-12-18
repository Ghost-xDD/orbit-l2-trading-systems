use alloy::primitives::{Address, U256};

use crate::inventory::InventoryBook;
use crate::proportion::SizeOutcome;
use crate::tripwire::ExitAction;
use crate::types::{Fraction, Position};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineCmd {
    CorrectReceived {
        leader: Address,
        token: Address,
        received: U256,
    },
    MarkFill {
        amount: U256,
    },
    AddFill {
        amount: U256,
    },
    CatchDown {
        have: U256,
    },
    ApplyExit(ExitAction),
}

pub fn compose_fraction(old: Fraction, new: Fraction) -> Fraction {
    let old_den = if old.den.is_zero() {
        U256::from(1)
    } else {
        old.den
    };
    let new_den = if new.den.is_zero() {
        U256::from(1)
    } else {
        new.den
    };
    let keep_num = old_den
        .saturating_sub(old.num)
        .saturating_mul(new_den.saturating_sub(new.num));
    let den = old_den.saturating_mul(new_den);
    let num = den.saturating_sub(keep_num);
    Fraction { num, den }
}

pub fn apply_cmd(pos: &mut Position, book: &mut InventoryBook, cmd: EngineCmd) {
    match cmd {
        EngineCmd::CorrectReceived {
            leader,
            token,
            received,
        } => book.correct_received(leader, token, received),
        EngineCmd::MarkFill { amount } => {
            pos.amount = amount;
            pos.fill_known = true;
        }
        EngineCmd::AddFill { amount } => {
            pos.amount = pos.amount.saturating_add(amount);
        }
        EngineCmd::CatchDown { have } => {
            pos.amount = pos.sold.saturating_add(have);
        }
        EngineCmd::ApplyExit(action) => match action {
            ExitAction::Ignore | ExitAction::EnqueueTier2 | ExitAction::ManualCatchup => {}
            ExitAction::Dump | ExitAction::PendingDump => {
                pos.claimed = true;
                if matches!(action, ExitAction::Dump) {
                    pos.sold = pos.amount;
                }
            }
            ExitAction::Slice(outcome) => match outcome {
                SizeOutcome::Send { slice, .. } => {
                    pos.sold = pos.sold.saturating_add(slice);
                    pos.carry = U256::ZERO;
                }
                SizeOutcome::Carry { new_carry } => {
                    pos.carry = new_carry;
                }
            },
            ExitAction::PendingFraction(f) => {
                pos.pending = Some(f);
            }
            ExitAction::ComposeFraction(f) => {
                let old = pos.pending.unwrap_or(Fraction {
                    num: U256::ZERO,
                    den: U256::from(1),
                });
                pos.pending = Some(compose_fraction(old, f));
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tripwire::decide_exit;
    use crate::types::{Decoded, ExitMode, LeaderTrade, MinOutBasis, Route, VenueId, USDG};
    use alloy::primitives::{Address, B256, U256};

    const LEADER: Address = Address::repeat_byte(0xaa);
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

    #[test]
    fn compose_is_multiplicative_on_the_remainder() {
        let a = Fraction {
            num: U256::from(1),
            den: U256::from(5),
        }; // 20%
        let b = Fraction {
            num: U256::from(1),
            den: U256::from(4),
        }; // 25% of leftover
        let c = compose_fraction(a, b);
        // keep = 0.8 * 0.75 = 0.6 → f = 0.4 → num/den = 2/5
        assert_eq!(c.num * U256::from(5), c.den * U256::from(2));
    }

    #[test]
    fn dump_then_second_decide_is_ignore() {
        let mut pos = base_pos(ExitMode::MirrorSell);
        let mut book = InventoryBook::default();
        apply_cmd(&mut pos, &mut book, EngineCmd::ApplyExit(ExitAction::Dump));
        assert!(pos.claimed);
        assert_eq!(pos.sold, pos.amount);

        let second = decide_exit(
            &Decoded::Exact(trade(true, 50)),
            &pos,
            None,
            false,
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        assert_eq!(second, ExitAction::Ignore);
    }

    #[test]
    fn add_fill_increments_amount_and_keeps_fill_known() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        pos.amount = U256::from(10);
        let mut book = InventoryBook::default();
        apply_cmd(
            &mut pos,
            &mut book,
            EngineCmd::MarkFill {
                amount: U256::from(10),
            },
        );
        apply_cmd(
            &mut pos,
            &mut book,
            EngineCmd::AddFill {
                amount: U256::from(5),
            },
        );
        assert_eq!(pos.amount, U256::from(15));
        assert!(pos.fill_known);
        assert!(pos.our_hash.is_none());
    }

    #[test]
    fn catch_down_sets_amount_to_sold_plus_have() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        pos.amount = U256::from(14);
        pos.sold = U256::from(4);
        let mut book = InventoryBook::default();
        apply_cmd(
            &mut pos,
            &mut book,
            EngineCmd::CatchDown {
                have: U256::from(6),
            },
        );
        assert_eq!(pos.amount, U256::from(10));
        assert_eq!(pos.sold, U256::from(4));
        assert!(pos.fill_known);
    }

    #[test]
    fn two_slices_increment_sold_at_apply() {
        let mut pos = base_pos(ExitMode::MirrorProportion);
        let mut book = InventoryBook::default();

        apply_cmd(
            &mut pos,
            &mut book,
            EngineCmd::ApplyExit(ExitAction::Slice(SizeOutcome::Send {
                slice: U256::from(10),
                min_out_amt: U256::from(1),
            })),
        );
        assert_eq!(pos.sold, U256::from(10));

        apply_cmd(
            &mut pos,
            &mut book,
            EngineCmd::ApplyExit(ExitAction::Slice(SizeOutcome::Send {
                slice: U256::from(10),
                min_out_amt: U256::from(1),
            })),
        );
        assert_eq!(pos.sold, U256::from(20));
    }
}
