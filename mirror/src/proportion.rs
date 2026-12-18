use alloy::primitives::{Address, U256};

use crate::inventory::LeaderInventory;
use crate::min_out::min_out;
use crate::roster::LeaderCfg;
use crate::types::{LeaderTrade, MinOutBasis, Position};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SizeOutcome {
    Send { slice: U256, min_out_amt: U256 },
    Carry { new_carry: U256 },
}

pub fn size_slice(
    trade: &LeaderTrade,
    pos: &Position,
    inv: &LeaderInventory,
    slippage_bps: u32,
    absolute_floor: U256,
    exit_floor: U256,
    exit_floor_bps: u32,
) -> SizeOutcome {
    let remaining = pos.amount.saturating_sub(pos.sold);
    let bag = remaining.saturating_add(pos.carry);
    let their_remaining = inv.received.saturating_sub(inv.sold);

    // Empty notebook is "we don't know", not "they just closed".
    // `amount_in >= 0` is always true, so this must return before that clamp.
    if their_remaining.is_zero() {
        return SizeOutcome::Carry {
            new_carry: pos.carry,
        };
    }

    let mut slice = if trade.amount_in >= their_remaining {
        bag
    } else {
        (remaining.saturating_mul(trade.amount_in) / their_remaining).saturating_add(pos.carry)
    };

    if slice > bag {
        slice = bag;
    }

    let (mut min_out_amt, basis) = min_out(trade, slice, slippage_bps, absolute_floor);

    match basis {
        MinOutBasis::Implied => {
            if !exit_floor.is_zero() && min_out_amt < exit_floor {
                return SizeOutcome::Carry { new_carry: slice };
            }
        }
        MinOutBasis::AbsoluteFloor => {
            if exit_floor_bps > 0 {
                if pos.amount.is_zero() {
                    return SizeOutcome::Carry {
                        new_carry: pos.carry,
                    };
                }
                if slice.saturating_mul(U256::from(10_000u64)) / pos.amount
                    < U256::from(exit_floor_bps)
                {
                    return SizeOutcome::Carry { new_carry: slice };
                }
            }
        }
        MinOutBasis::None => {}
    }

    let leftover = bag.saturating_sub(slice);
    if !leftover.is_zero()
        && fails_floor(
            trade,
            leftover,
            pos.amount,
            slippage_bps,
            absolute_floor,
            exit_floor,
            exit_floor_bps,
        )
    {
        slice = bag;
        let (new_min_out, _) = min_out(trade, slice, slippage_bps, absolute_floor);
        min_out_amt = new_min_out;
    }

    SizeOutcome::Send { slice, min_out_amt }
}

/// Follow-on buy in **funding** units.
/// `our_add = our_size × min(1, their_amount_out_min / their_token_remaining)`.
/// `our_size` is this leader's `size_by_asset` for their funding. Never `pos.amount`.
pub fn size_add(
    trade: &LeaderTrade,
    our_size: U256,
    their_remaining_before: U256,
    slippage_bps: u32,
    absolute_floor: U256,
    exit_floor: U256,
) -> SizeOutcome {
    let their_add = trade.amount_out_min;
    if our_size.is_zero() || their_remaining_before.is_zero() || their_add.is_zero() {
        return SizeOutcome::Carry {
            new_carry: U256::ZERO,
        };
    }

    let slice = if their_add >= their_remaining_before {
        our_size
    } else {
        our_size.saturating_mul(their_add) / their_remaining_before
    };
    if slice.is_zero() {
        return SizeOutcome::Carry {
            new_carry: U256::ZERO,
        };
    }

    let (min_out_amt, basis) = min_out(trade, slice, slippage_bps, absolute_floor);
    if matches!(basis, MinOutBasis::Implied) && !exit_floor.is_zero() && min_out_amt < exit_floor {
        return SizeOutcome::Carry { new_carry: slice };
    }

    SizeOutcome::Send { slice, min_out_amt }
}

/// First Exact buy, and every Exact buy while `match_leader` is on.
/// Knob off: `size_by_asset[funding]`. Knob on: `min(amount_in, cap)`.
/// Missing or zero cap → `None` (`Skip(NoSizeForAsset)`).
pub fn buy_size(cfg: &LeaderCfg, funding: Address, amount_in: U256) -> Option<U256> {
    if !cfg.match_leader {
        return cfg.size_by_asset.get(&funding).copied();
    }
    let cap = cfg.match_cap_by_asset.get(&funding).copied()?;
    if cap.is_zero() {
        return None;
    }
    Some(amount_in.min(cap))
}

fn fails_floor(
    trade: &LeaderTrade,
    size: U256,
    pos_amount: U256,
    slippage_bps: u32,
    absolute_floor: U256,
    exit_floor: U256,
    exit_floor_bps: u32,
) -> bool {
    let (min_out_amt, basis) = min_out(trade, size, slippage_bps, absolute_floor);
    match basis {
        MinOutBasis::Implied => !exit_floor.is_zero() && min_out_amt < exit_floor,
        MinOutBasis::AbsoluteFloor => {
            if exit_floor_bps == 0 {
                false
            } else if pos_amount.is_zero() {
                true
            } else {
                size.saturating_mul(U256::from(10_000u64)) / pos_amount < U256::from(exit_floor_bps)
            }
        }
        MinOutBasis::None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ExitMode, MinOutBasis, Route, VenueId, USDG, WETH};
    use alloy::primitives::{Address, B256, U256};

    fn buy_trade(aom: u64) -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x02),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::E492,
            token: Address::repeat_byte(0x11),
            amount_in: U256::from(20),
            amount_out_min: U256::from(aom),
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    fn sell_trade(amount_in: u64, aom: u64) -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::E492,
            token: Address::repeat_byte(0x11),
            amount_in: U256::from(amount_in),
            amount_out_min: U256::from(aom),
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            min_out_basis: if aom == 0 {
                MinOutBasis::AbsoluteFloor
            } else {
                MinOutBasis::Implied
            },
            is_sell: true,
            unknown_cmd: 0,
        }
    }

    fn pos(amount: u64, sold: u64, carry: u64) -> Position {
        Position {
            token: Address::repeat_byte(0x11),
            amount: U256::from(amount),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorProportion,
            sold: U256::from(sold),
            carry: U256::from(carry),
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

    fn inv(received: u64, sold: u64) -> LeaderInventory {
        LeaderInventory {
            received: U256::from(received),
            sold: U256::from(sold),
            receipt_resolved: true,
            needs_raise: false,
        }
    }

    #[test]
    fn twenty_percent_of_remaining() {
        // they sell 20 of remaining 100; we hold 50 sold 0 → slice 10
        let out = size_slice(
            &sell_trade(20, 10),
            &pos(50, 0, 0),
            &inv(100, 0),
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, U256::from(10)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn clamp_to_fraction_one_when_they_close() {
        let out = size_slice(
            &sell_trade(100, 1),
            &pos(50, 0, 0),
            &inv(100, 0),
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, U256::from(50)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn slice_uses_combined_fill_not_first_buy_only() {
        let out = size_slice(
            &sell_trade(55, 1),
            &pos(15, 0, 0),
            &inv(100, 0),
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, U256::from(8)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn zero_their_remaining_is_carry_not_dump() {
        let out = size_slice(
            &sell_trade(1, 1),
            &pos(50, 0, 0),
            &inv(50, 50),
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        match out {
            SizeOutcome::Carry { new_carry } => assert_eq!(new_carry, U256::ZERO),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn zero_their_remaining_keeps_existing_carry() {
        let out = size_slice(
            &sell_trade(100, 1),
            &pos(50, 0, 5),
            &inv(50, 50),
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        match out {
            SizeOutcome::Carry { new_carry } => assert_eq!(new_carry, U256::from(5)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn implied_sub_floor_goes_to_carry() {
        // amount_out_min / amount_in = 1:1; slice 1 of 100 → implied 1 < exit_floor 50
        let out = size_slice(
            &sell_trade(1, 1),
            &pos(100, 0, 0),
            &inv(100, 0),
            0,
            U256::from(1),
            U256::from(50),
            0,
        );
        match out {
            SizeOutcome::Carry { new_carry } => assert_eq!(new_carry, U256::from(1)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn last_remainder_flattens_dust_leftover() {
        // slice would leave 1; leftover implied < exit_floor → sell all remaining
        let out = size_slice(
            &sell_trade(99, 99),
            &pos(100, 0, 0),
            &inv(100, 0),
            0,
            U256::from(1),
            U256::from(50),
            0,
        );
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, U256::from(100)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn carry_is_added_to_slice_not_denominator() {
        // they sell 20 of remaining 100; we hold 50 sold 0 carry 5 → slice 15
        let out = size_slice(
            &sell_trade(20, 10),
            &pos(50, 0, 5),
            &inv(100, 0),
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, U256::from(15)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn leader_sell_after_take_profit_scales_what_is_left() {
        // Bought 100, TP booked 25 sold. Leader still holds 1000 and sells half.
        let out = size_slice(
            &sell_trade(500, 10),
            &pos(100, 25, 0),
            &inv(1000, 0),
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, U256::from(37)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn second_slice_uses_reduced_our_sold() {
        let out = size_slice(
            &sell_trade(20, 10),
            &pos(50, 10, 0),
            &inv(80, 0),
            0,
            U256::from(1),
            U256::ZERO,
            0,
        );
        // remaining them 80, sell 20 → 25%; our remaining 40 → slice 10
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, U256::from(10)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn add_is_our_size_times_their_fraction() {
        // they add 40 of remaining 100; our size 0.5 USDG → 0.2 USDG
        let our_size = U256::from(500_000);
        let out = size_add(
            &buy_trade(40),
            our_size,
            U256::from(100),
            0,
            U256::from(1),
            U256::ZERO,
        );
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, U256::from(200_000)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn add_is_not_their_exact_amount_or_our_token_bag() {
        let our_size = U256::from(500_000);
        let token_bag = U256::from(607_063_106_043_284_563_442u128);
        let out = size_add(
            &buy_trade(20),
            our_size,
            U256::from(100),
            0,
            U256::from(1),
            U256::ZERO,
        );
        match out {
            SizeOutcome::Send { slice, .. } => {
                assert_eq!(slice, U256::from(100_000));
                assert_ne!(slice, our_size);
                assert_ne!(slice, token_bag);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn add_fraction_above_one_is_one_of_our_sizes() {
        let our_size = U256::from(500_000);
        let out = size_add(
            &buy_trade(500),
            our_size,
            U256::from(100),
            0,
            U256::from(1),
            U256::ZERO,
        );
        match out {
            SizeOutcome::Send { slice, .. } => assert_eq!(slice, our_size),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn add_zero_their_remaining_carries() {
        let out = size_add(
            &buy_trade(20),
            U256::from(500_000),
            U256::ZERO,
            0,
            U256::from(1),
            U256::ZERO,
        );
        match out {
            SizeOutcome::Carry { .. } => {}
            other => panic!("{other:?}"),
        }
    }

    fn match_cfg(cap_asset: Address, cap: U256) -> LeaderCfg {
        let mut cfg = LeaderCfg::default();
        cfg.match_leader = true;
        cfg.match_cap_by_asset.insert(cap_asset, cap);
        cfg
    }

    #[test]
    fn buy_size_knob_off_uses_size_by_asset() {
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset.insert(USDG, U256::from(20_000_000u64));
        assert_eq!(
            buy_size(&cfg, USDG, U256::from(97_000_000u64)),
            Some(U256::from(20_000_000u64))
        );
        assert_eq!(buy_size(&cfg, WETH, U256::from(1)), None);
    }

    #[test]
    fn buy_size_match_usdg_caps_at_200e6() {
        let cfg = match_cfg(USDG, U256::from(200_000_000u64));
        for (amount, want) in [
            (97_000_000u64, 97_000_000u64),
            (100_000_000, 100_000_000),
            (150_000_000, 150_000_000),
            (400_000_000, 200_000_000),
        ] {
            assert_eq!(
                buy_size(&cfg, USDG, U256::from(amount)),
                Some(U256::from(want)),
                "{amount}"
            );
        }
    }

    #[test]
    fn buy_size_match_weth_below_and_above_cap() {
        let cap = U256::from(50_000_000_000_000_000u64);
        let cfg = match_cfg(WETH, cap);
        assert_eq!(
            buy_size(&cfg, WETH, U256::from(10_000_000_000_000_000u64)),
            Some(U256::from(10_000_000_000_000_000u64))
        );
        assert_eq!(
            buy_size(&cfg, WETH, U256::from(80_000_000_000_000_000u64)),
            Some(cap)
        );
    }

    #[test]
    fn buy_size_match_missing_or_zero_cap_is_none() {
        let mut cfg = LeaderCfg::default();
        cfg.match_leader = true;
        assert_eq!(buy_size(&cfg, USDG, U256::from(97_000_000u64)), None);
        cfg.match_cap_by_asset.insert(USDG, U256::ZERO);
        assert_eq!(buy_size(&cfg, USDG, U256::from(97_000_000u64)), None);
    }

    #[test]
    fn add_zero_our_size_carries() {
        let out = size_add(
            &buy_trade(20),
            U256::ZERO,
            U256::from(100),
            0,
            U256::from(1),
            U256::ZERO,
        );
        match out {
            SizeOutcome::Carry { .. } => {}
            other => panic!("{other:?}"),
        }
    }
}
