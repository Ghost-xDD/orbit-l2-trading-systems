use alloy::primitives::{Address, U256};

use crate::decode::Log;

/// USDG/WETH v3 pool at fee 100. Derived by `v3_pool` and used as the hop payer
/// in `ur_v3_v4_chain_buy.bin`.
pub const WETH_USDG_V3: Address = alloy::primitives::address!("52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca");

pub fn v3_swap_topic() -> [u8; 32] {
    hex_topic("c42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67")
}

pub fn modify_liquidity_topic() -> [u8; 32] {
    hex_topic("f208f4912782fd25c7f114ca3723a2d5dd6f3bcc3ac8db5af63baa85f711d5ec")
}

/// Dollars for a buy. USDG is the amount itself. WETH and native ETH use the
/// USDG/WETH pool price. Anything else is unscored.
pub fn print_dollars(spend: [u8; 20], raw: u128, weth_sqrt: Option<U256>, usd_per_raw: f64) -> (f64, bool) {
    let spend = Address::from(spend);
    if spend == mirror::types::USDG {
        return (raw as f64 / 1_000_000.0, true);
    }
    if spend == mirror::types::WETH || spend == Address::ZERO {
        let Some(sqrt) = weth_sqrt else {
            return (0.0, false);
        };
        let Some(micros) = usdg_micros_for_weth(raw, sqrt) else {
            return (0.0, false);
        };
        return (micros as f64 / 1_000_000.0, true);
    }
    if usd_per_raw > 0.0 {
        return (raw as f64 * usd_per_raw, true);
    }
    (0.0, false)
}

/// WETH is token0 and USDG is token1 in the fee-100 pool, so
/// `usdg_raw = weth_wei * sqrtPrice^2 / 2^192`.
pub fn usdg_micros_for_weth(wei: u128, sqrt_price_x96: U256) -> Option<u128> {
    if sqrt_price_x96.is_zero() {
        return None;
    }
    let squared = sqrt_price_x96.checked_mul(sqrt_price_x96)?;
    let micros = U256::from(wei).checked_mul(squared)? >> 192;
    u128::try_from(micros).ok()
}

pub fn sqrt_price_x96(data: &[u8]) -> Option<U256> {
    let word = data.get(64..96)?;
    Some(U256::from_be_slice(word))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiquidityChange {
    pub pool: [u8; 32],
    pub tick_lower: i32,
    pub tick_upper: i32,
    pub delta: i128,
}

/// `ModifyLiquidity(bytes32 indexed id, address indexed sender, int24 tickLower, int24 tickUpper, int256 liquidityDelta, bytes32 salt)`
pub fn read_modify_liquidity(log: &Log) -> Option<LiquidityChange> {
    if log.topics.first() != Some(&modify_liquidity_topic()) || log.topics.len() < 2 || log.data.len() < 128 {
        return None;
    }
    let lower = i24(&word(&log.data, 0)?);
    let upper = i24(&word(&log.data, 1)?);
    let delta = i256(&word(&log.data, 2)?);
    Some(LiquidityChange {
        pool: log.topics[1],
        tick_lower: lower,
        tick_upper: upper,
        delta,
    })
}

fn word(data: &[u8], index: usize) -> Option<[u8; 32]> {
    data.get(index * 32..index * 32 + 32)?.try_into().ok()
}

fn i24(word: &[u8; 32]) -> i32 {
    let raw = i32::from_be_bytes([0, word[29], word[30], word[31]]);
    if word[29] & 0x80 != 0 { raw | !0x00ff_ffff } else { raw }
}

fn i256(word: &[u8; 32]) -> i128 {
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&word[16..]);
    i128::from_be_bytes(raw)
}

/// Token amounts for liquidity L between two ticks at `sqrt_price_x96`.
/// Amount0 is currency0, amount1 is currency1.
pub fn amounts_for_liquidity(
    liquidity: u128,
    tick_lower: i32,
    tick_upper: i32,
    sqrt_price_x96: U256,
) -> Option<(u128, u128)> {
    let sqrt_a = sqrt_at_tick(tick_lower)?;
    let sqrt_b = sqrt_at_tick(tick_upper)?;
    let (sqrt_a, sqrt_b) = if sqrt_a > sqrt_b { (sqrt_b, sqrt_a) } else { (sqrt_a, sqrt_b) };
    let sqrt = if sqrt_price_x96 < sqrt_a {
        sqrt_a
    } else if sqrt_price_x96 > sqrt_b {
        sqrt_b
    } else {
        sqrt_price_x96
    };
    let amount0 = if sqrt >= sqrt_b {
        U256::ZERO
    } else {
        let numer: U256 = U256::from(liquidity) << 96;
        numer.checked_mul(sqrt_b - sqrt)? / sqrt_b / sqrt
    };
    let amount1 = if sqrt <= sqrt_a {
        U256::ZERO
    } else {
        U256::from(liquidity).checked_mul(sqrt - sqrt_a)? >> 96
    };
    Some((u128::try_from(amount0).ok()?, u128::try_from(amount1).ok()?))
}

pub fn sqrt_at_tick(tick: i32) -> Option<U256> {
    let abs = tick.unsigned_abs() as u32;
    if abs > 887272 {
        return None;
    }
    let mut ratio = if abs & 0x1 != 0 {
        U256::from_str_radix("fffcb933bd6fad37aa2d162d1a594001", 16).unwrap()
    } else {
        U256::from(1u8) << 128
    };
    let muls: [(u32, &str); 19] = [
        (0x2, "fff97272373d413259a46990580e213a"),
        (0x4, "fff2e50f5f656932ef12357cf3c7fdcc"),
        (0x8, "ffe5caca7e10e4e61c3624eaa0941cd0"),
        (0x10, "ffcb9843d60f6159c9db58835c926644"),
        (0x20, "ff973b41fa98c081472e6896dfb254c0"),
        (0x40, "ff2ea16466c96a3843ec78b326b52861"),
        (0x80, "fe5dee046a99a2a811c461f1969c3053"),
        (0x100, "fcbe86c7900a88aedcffc83b479aa3a4"),
        (0x200, "f987a7253ac413176f2b074cf7815e54"),
        (0x400, "f3392b0822b70005940c7a398e4b70f3"),
        (0x800, "e7159475a2c29b7443b29c7fa6e889d9"),
        (0x1000, "d097f3bdfd2022b8845ad8f792aa5825"),
        (0x2000, "a9f746462d870fdf8a65dc1f90e061e5"),
        (0x4000, "70d869a156d2a1b890bb3df62baf32f7"),
        (0x8000, "31be135f97d08fd981231505542fcfa6"),
        (0x10000, "9aa508b5b7a84e1c677de54f3e99bc9"),
        (0x20000, "5d6af8dedb81196699c329225ee604"),
        (0x40000, "2216e584f5fa1ea926041bedfe98"),
        (0x80000, "48a170391f7dc42444e8fa2"),
    ];
    for (bit, hex) in muls {
        if abs & bit != 0 {
            let factor = U256::from_str_radix(hex, 16).unwrap();
            ratio = (ratio * factor) >> 128;
        }
    }
    if tick > 0 {
        ratio = U256::MAX / ratio;
    }
    let sqrt = (ratio >> 32) + if ratio & U256::from(u32::MAX) == U256::ZERO { U256::ZERO } else { U256::from(1u8) };
    Some(sqrt)
}

fn hex_topic(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_zero_is_two_to_the_96() {
        let sqrt = sqrt_at_tick(0).unwrap();
        assert_eq!(sqrt, U256::from(1u8) << 96);
    }

    #[test]
    fn tick_one_follows_the_uniswap_formula() {
        assert_eq!(
            sqrt_at_tick(1).unwrap(),
            U256::from_str_radix("79232123823359799118286999568", 10).unwrap()
        );
    }

    #[test]
    fn one_weth_at_raw_price_one_is_a_trillion_usdg() {
        let sqrt = U256::from(1u8) << 96;
        let micros = usdg_micros_for_weth(1_000_000_000_000_000_000, sqrt).unwrap();
        assert_eq!(micros, 1_000_000_000_000_000_000);
        let (dollars, sized) = print_dollars(<[u8; 20]>::from(mirror::types::WETH), 1_000_000_000_000_000_000, Some(sqrt), 0.0);
        assert!(sized);
        assert_eq!(dollars, 1_000_000_000_000.0);
    }

    #[test]
    fn usdg_is_the_amount_and_an_unknown_token_is_unscored() {
        let (dollars, sized) = print_dollars(<[u8; 20]>::from(mirror::types::USDG), 600_000_000, None, 0.0);
        assert!(sized);
        assert_eq!(dollars, 600.0);
        let (_, sized) = print_dollars([9u8; 20], 1, None, 0.0);
        assert!(!sized);
        let (_, sized) = print_dollars(<[u8; 20]>::from(mirror::types::WETH), 1, None, 0.0);
        assert!(!sized);
    }
}
