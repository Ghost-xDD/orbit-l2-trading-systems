use alloy::primitives::U256;

use crate::types::{LeaderTrade, MinOutBasis, VenueId};

pub const GMGN_INPUT_SKIM_BPS: u32 = 100; // spec §7.7 — explicit per route source
pub const DEFAULT_SLIPPAGE_BPS: u32 = 500;

pub fn min_out(
    trade: &LeaderTrade,
    our_size: U256,
    slippage_bps: u32,
    absolute_floor: U256,
) -> (U256, MinOutBasis) {
    if trade.amount_out_min.is_zero() {
        return (absolute_floor, MinOutBasis::AbsoluteFloor);
    }
    let implied_in = if trade.venue == VenueId::Gmgn {
        trade.amount_in * U256::from(10_000 - GMGN_INPUT_SKIM_BPS) / U256::from(10_000u64)
    } else {
        trade.amount_in
    };
    if implied_in.is_zero() {
        return (absolute_floor, MinOutBasis::AbsoluteFloor);
    }
    let raw = trade.amount_out_min * our_size / implied_in;
    let discounted =
        raw * U256::from(10_000u32.saturating_sub(slippage_bps)) / U256::from(10_000u64);
    (discounted, MinOutBasis::Implied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Hop, Route};
    use alloy::primitives::{Address, B256};
    use std::str::FromStr;

    fn dummy_trade() -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0x02),
            venue: VenueId::E492,
            token: Address::repeat_byte(0x03),
            amount_in: U256::from(100u64),
            amount_out_min: U256::from(50u64),
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0xde, 0xad, 0xbe, 0xef],
            },
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    #[test]
    fn implied_is_ratio_times_size() {
        let t = dummy_trade();
        let (out, basis) = min_out(&t, U256::from(20u64), 0, U256::from(1));
        assert_eq!(basis, MinOutBasis::Implied);
        assert_eq!(out, U256::from(10u64)); // 50 * 20 / 100
    }

    #[test]
    fn gmgn_skim_raises_the_floor() {
        let mut t = dummy_trade();
        t.venue = VenueId::Gmgn;
        t.amount_in = U256::from(10_000u64);
        t.amount_out_min = U256::from(10_000u64);
        let (out, _) = min_out(&t, U256::from(10_000u64), 0, U256::from(1));
        // implied_in = 9900, raw = 10000 * 10000 / 9900
        assert_eq!(
            out,
            U256::from(10_000u64) * U256::from(10_000u64) / U256::from(9_900u64)
        );
    }

    #[test]
    fn zero_leader_aom_uses_absolute_floor() {
        let mut t = dummy_trade();
        t.amount_out_min = U256::ZERO;
        let (out, basis) = min_out(&t, U256::from(1), 0, U256::from(7));
        assert_eq!(basis, MinOutBasis::AbsoluteFloor);
        assert_eq!(out, U256::from(7));
    }

    #[test]
    fn slippage_bps_discounts() {
        let mut t = dummy_trade();
        t.amount_in = U256::from(100u64);
        t.amount_out_min = U256::from(100u64);
        let (out, _) = min_out(&t, U256::from(100u64), 500, U256::from(1));
        assert_eq!(out, U256::from(95u64));
    }

    fn incident_3a13() -> (LeaderTrade, U256) {
        let mut t = dummy_trade();
        t.venue = VenueId::X39;
        t.amount_in = U256::from(125_000_000_000_000_000u128);
        t.amount_out_min = U256::from_str("21189603255529479213404286").unwrap();
        t.route = Route::Uniswap(vec![Hop {
            command_type: 3,
            token_in: Address::ZERO,
            token_out: Address::repeat_byte(0x03),
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        }]);
        (t, U256::from(0x775f05a074000u64))
    }

    #[test]
    fn incident_3a13_500_bps_matches_reverted_calldata() {
        let (t, size) = incident_3a13();
        let (out, basis) = min_out(&t, size, 500, U256::from(1));
        assert_eq!(basis, MinOutBasis::Implied);
        assert_eq!(out, U256::from_str("338186067958250488245932").unwrap());
    }

    #[test]
    fn incident_3a13_3000_bps_clears_block82_quote() {
        let (t, size) = incident_3a13();
        let (out, _) = min_out(&t, size, 3000, U256::from(1));
        let q82 = U256::from_str("295877000000000000000000").unwrap();
        assert!(out > U256::ZERO && out < q82, "{out}");
    }
}
