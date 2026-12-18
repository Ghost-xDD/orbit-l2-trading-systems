//! Gwei → on-chain fee fields for Robinhood Chain Instant buys.

/// EIP-1559 fee fields derived from a single gwei knob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeSpec {
    pub max_fee_per_gas: u128,
    pub max_priority_fee_per_gas: u128,
}

const WEI_PER_GWEI: f64 = 1_000_000_000.0;

/// Convert a gwei amount to wei (`gwei * 1e9`). Rounds to nearest integer wei.
pub fn gwei_to_wei(gwei: f64) -> u128 {
    if !gwei.is_finite() || gwei <= 0.0 {
        return 0;
    }
    (gwei * WEI_PER_GWEI).round() as u128
}

/// Map a dashboard gwei knob to EIP-1559 fee fields.
///
/// Fee model pinned to a live RBH Instant launch (type-2 EIP-1559):
/// `0x9148618e457458857ac6391db49fc76e3da34e0112d8f529a65960e877e0bba3` (RBH token).
/// Observed: `max_fee_per_gas = 0x358c980` (56_000_000 wei = 0.056 gwei),
/// `max_priority_fee_per_gas = 0`.
///
/// Dashboard mapping: `max_fee_per_gas = gwei * 1e9`, `max_priority_fee_per_gas = 0`.
/// Robinhood Chain does not use a priority tip on Instant launches; the single gwei
/// knob controls the fee cap only.
pub fn fees_from_gwei(gwei: f64) -> FeeSpec {
    let wei = gwei_to_wei(gwei);
    FeeSpec {
        max_fee_per_gas: wei,
        max_priority_fee_per_gas: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gwei_to_wei_one_gwei() {
        assert_eq!(gwei_to_wei(1.0), 1_000_000_000);
    }

    #[test]
    fn gwei_to_wei_fractional() {
        assert_eq!(gwei_to_wei(0.1), 100_000_000);
    }

    #[test]
    fn gwei_to_wei_zero_and_negative() {
        assert_eq!(gwei_to_wei(0.0), 0);
        assert_eq!(gwei_to_wei(-1.0), 0);
    }

    #[test]
    fn fees_from_gwei_scales_max_fee_only() {
        let fees = fees_from_gwei(2.5);
        assert_eq!(fees.max_fee_per_gas, 2_500_000_000);
        assert_eq!(fees.max_priority_fee_per_gas, 0);
    }

    #[test]
    fn fees_from_gwei_matches_default_dashboard_knob() {
        let fees = fees_from_gwei(0.1);
        assert_eq!(fees.max_fee_per_gas, 100_000_000);
        assert_eq!(fees.max_priority_fee_per_gas, 0);
    }

    #[test]
    fn fees_from_gwei_matches_rbh_launch_reference_tx() {
        // RBH Instant launch: 0x9148618e…bba3 — max_fee=0x358c980, priority=0
        let fees = fees_from_gwei(0.056);
        assert_eq!(fees.max_fee_per_gas, 56_000_000);
        assert_eq!(fees.max_priority_fee_per_gas, 0);
    }
}
