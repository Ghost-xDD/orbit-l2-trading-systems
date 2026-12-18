//! Gwei → on-chain fee fields for Robinhood Chain.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeSpec {
    pub max_fee_per_gas: u128,
    pub max_priority_fee_per_gas: u128,
}

const WEI_PER_GWEI: f64 = 1_000_000_000.0;

pub fn gwei_to_wei(gwei: f64) -> u128 {
    if !gwei.is_finite() || gwei <= 0.0 {
        return 0;
    }
    (gwei * WEI_PER_GWEI).round() as u128
}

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
    fn fees_from_gwei_scales_max_fee_only() {
        let fees = fees_from_gwei(0.1);
        assert_eq!(fees.max_fee_per_gas, 100_000_000);
        assert_eq!(fees.max_priority_fee_per_gas, 0);
    }
}
