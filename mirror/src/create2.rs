//! CREATE2 pool addresses from calldata. The fire path may not call
//! `getPool` / `getPair`; both hashes were proven against this chain's
//! factories on 2026-09-05 (spec §2).

use alloy::primitives::{address, b256, keccak256, Address, B256, U256};

pub const V3_FACTORY: Address = address!("1f7d7550B1b028f7571E69A784071F0205FD2EfA");
/// Same init hash as `V3_FACTORY`; used by inner `0xb2d8ed81…` on 80c9 x39 hops.
pub const V3_FACTORY_E519: Address = address!("e51960f1b45f1c9fb6d166e6a884f866fc70433b");
pub const V3_INIT_CODE_HASH: B256 =
    b256!("e34f199b19b2b4f47f68442619d555527d244f78a3297ea89325f843f87b8b54");
pub const V2_FACTORY: Address = address!("8bcEaA40B9AcdfAedF85AdF4FF01F5Ad6517937f");
pub const V2_INIT_CODE_HASH: B256 =
    b256!("96e8ac4277198ff8b6f785478aa9a39f403cb768dd02cbee326c3e7da348845f");
/// c062 hop inner: EIP-1167 V3 clone. Salt is `keccak(abi.encode(t0, t1, tick))`.
pub const V3_FACTORY_C062: Address = address!("1ac9db4a2608ba45d6127b1737949b51bb54b7f3");
pub const V3_CLONE_INIT_C062: B256 =
    b256!("2a16e4a055eca1bf027a534adf1626e905f61a8fd28055bbcc8787c573c76e33");

fn sorted(a: Address, b: Address) -> (Address, Address) {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
}

/// Uniswap V3 pool for `(a, b, fee)`: `CREATE2(factory, keccak(abi.encode(t0, t1, fee)), hash)`.
pub fn v3_pool(a: Address, b: Address, fee: u32) -> Address {
    v3_pool_on(V3_FACTORY, a, b, fee)
}

/// V3 CREATE2 against a pinned factory that shares `V3_INIT_CODE_HASH`.
pub fn v3_pool_on(factory: Address, a: Address, b: Address, fee: u32) -> Address {
    let (t0, t1) = sorted(a, b);
    let mut salt_pre = [0u8; 96];
    salt_pre[12..32].copy_from_slice(t0.as_slice());
    salt_pre[44..64].copy_from_slice(t1.as_slice());
    salt_pre[64..96].copy_from_slice(&U256::from(fee).to_be_bytes::<32>());
    factory.create2(keccak256(salt_pre), V3_INIT_CODE_HASH)
}

/// V3 clone pool: `CREATE2(factory, keccak(abi.encode(t0, t1, tick)), cloneInit)`.
pub fn v3_clone_pool(
    factory: Address,
    init_hash: B256,
    a: Address,
    b: Address,
    tick: u32,
) -> Address {
    let (t0, t1) = sorted(a, b);
    let mut salt_pre = [0u8; 96];
    salt_pre[12..32].copy_from_slice(t0.as_slice());
    salt_pre[44..64].copy_from_slice(t1.as_slice());
    salt_pre[64..96].copy_from_slice(&U256::from(tick).to_be_bytes::<32>());
    factory.create2(keccak256(salt_pre), init_hash)
}

/// Uniswap V2 pair for `(a, b)`: `CREATE2(factory, keccak(t0 ++ t1), hash)`.
pub fn v2_pair(a: Address, b: Address) -> Address {
    let (t0, t1) = sorted(a, b);
    let mut salt_pre = [0u8; 40];
    salt_pre[..20].copy_from_slice(t0.as_slice());
    salt_pre[20..].copy_from_slice(t1.as_slice());
    V2_FACTORY.create2(keccak256(salt_pre), V2_INIT_CODE_HASH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{USDG, WETH};

    const SPY: Address = address!("117cc2133c37B721F49dE2A7a74833232B3B4C0C");

    #[test]
    fn v3_pool_matches_factory_get_pool() {
        assert_eq!(
            v3_pool(WETH, USDG, 100),
            address!("52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca")
        );
        assert_eq!(
            v3_pool(USDG, WETH, 100),
            address!("52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca"),
            "argument order must not matter"
        );
        assert_eq!(
            v3_pool(WETH, SPY, 500),
            address!("DDCBBa3666f578E3F09516f21Ff85BFee859AB5e")
        );
    }

    #[test]
    fn c062_clone_matches_receipt_pool() {
        let meme = address!("b525b9718243d9fb790d5bdb2313abd746666666");
        assert_eq!(
            v3_clone_pool(V3_FACTORY_C062, V3_CLONE_INIT_C062, WETH, meme, 200),
            address!("1602f58e62adb60927ec314145a19617507dfb78")
        );
        assert_eq!(
            v3_clone_pool(V3_FACTORY_C062, V3_CLONE_INIT_C062, meme, WETH, 200),
            address!("1602f58e62adb60927ec314145a19617507dfb78"),
            "argument order must not matter"
        );
    }

    #[test]
    fn v2_pair_matches_factory_get_pair() {
        let meme = address!("8e62F281f282686fCa6dCB39288069a93fC23F1c");
        assert_eq!(
            v2_pair(WETH, meme),
            address!("451c0DA3b774045a822A129eeDcc5C667DcbfDD8")
        );
        assert_eq!(v2_pair(meme, WETH), v2_pair(WETH, meme));
    }
}
