use crate::types::TokenLaunch;
use alloy::primitives::{b256, Address, B256};
use alloy::rpc::types::Log;

pub const WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";

/// Uniswap V3 factory on Robinhood Chain. Used both by `main::run_ingestion`
/// (to subscribe to its `PoolCreated` stream) and by `copytrade::resolve`'s
/// `resolve_launch` (to query `getPool` directly for a token the radar's own
/// ingestion hasn't seen — see
/// docs/superpowers/plans/2026-07-23-copytrade-follower.md "Seam 3").
pub const V3_FACTORY: &str = "0x1f7d7550B1b028f7571E69A784071F0205FD2EfA";

/// keccak256("PoolCreated(address,address,uint24,int24,address)") — Uniswap V3.
/// Verified against Robinhood Chain in Task 3.
pub const POOL_CREATED_TOPIC0: B256 =
    b256!("783cca1c0412dd0d695e784568c96da2e9c22ff989357a2e8b1d9b2b4e6b7118");

/// Given the two pool tokens (as lowercase-able hex), decide which is the
/// meme token and whether WETH is token0. Returns None if neither is WETH.
///
/// The returned `TokenLaunch` stores addresses lowercased, honoring the Task 2
/// invariant that `token_address`/`pool_address` are the UNIQUE key / FK join
/// key and must be normalized before persistence.
pub fn decode_pool_created(
    token0: &str,
    token1: &str,
    fee: u32,
    pool: &str,
    block: u64,
) -> Option<TokenLaunch> {
    let t0 = token0.to_lowercase();
    let t1 = token1.to_lowercase();
    let weth_is_token0 = t0 == WETH;
    let weth_is_token1 = t1 == WETH;
    if !weth_is_token0 && !weth_is_token1 {
        return None; // not a WETH-quoted pool; out of scope for Phase 1
    }
    let token_address = if weth_is_token0 { t1 } else { t0 };
    Some(TokenLaunch {
        token_address,
        pool_address: pool.to_lowercase(),
        weth_is_token0,
        fee_tier: fee,
        deployer: None,
        launch_block: block,
    })
}

/// Convert a raw Uniswap V3 `PoolCreated` log into a `TokenLaunch`.
///
/// Event: `PoolCreated(address indexed token0, address indexed token1,
/// uint24 indexed fee, int24 tickSpacing, address pool)`.
/// - `topics[0]` = event signature (must equal `POOL_CREATED_TOPIC0`)
/// - `topics[1]` = token0, `topics[2]` = token1, `topics[3]` = fee
/// - non-indexed data is `(int24 tickSpacing, address pool)` = two 32-byte
///   words; `pool` is the SECOND word, right-aligned → `data[44..64]`.
pub fn launch_from_log(log: &Log) -> Option<TokenLaunch> {
    let topics = log.topics();
    if topics.len() < 4 {
        return None;
    }
    if topics[0] != POOL_CREATED_TOPIC0 {
        return None;
    }
    let token0 = Address::from_word(topics[1]);
    let token1 = Address::from_word(topics[2]);
    let fee = u32::from_be_bytes(topics[3].0[28..32].try_into().ok()?);
    // pool address is the last 20 bytes of the second data word (bytes 32..64)
    let data = log.data().data.as_ref();
    if data.len() < 64 {
        return None;
    }
    let pool = Address::from_slice(&data[44..64]);
    let block = log.block_number.unwrap_or_default();
    decode_pool_created(
        &format!("{token0:#x}"),
        &format!("{token1:#x}"),
        fee,
        &format!("{pool:#x}"),
        block,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Address, Bytes, LogData, B256};

    /// Build the 32-byte topic word for an address (right-aligned).
    fn addr_word(addr: &str) -> B256 {
        let a: Address = addr.parse().unwrap();
        a.into_word()
    }

    /// Build a fee topic word (uint24, right-aligned in 32 bytes).
    fn fee_word(fee: u32) -> B256 {
        let mut w = [0u8; 32];
        w[28..32].copy_from_slice(&fee.to_be_bytes());
        B256::from(w)
    }

    #[test]
    fn launch_from_log_extracts_fields() {
        let weth: Address = WETH.parse().unwrap();
        let vibecat = "0x2355431b83b1a8e40172d099d90243d8d666b56b";
        let pool: Address = "0x2d71816d8c5017524051f9b7ccf4ed0eae620383"
            .parse()
            .unwrap();

        // data = (int24 tickSpacing, address pool): two 32-byte words.
        let mut data = [0u8; 64];
        data[44..64].copy_from_slice(pool.as_slice());

        let inner = LogData::new_unchecked(
            vec![
                POOL_CREATED_TOPIC0,
                weth.into_word(),
                addr_word(vibecat),
                fee_word(10000),
            ],
            Bytes::from(data.to_vec()),
        );
        let log = Log {
            inner: alloy::primitives::Log {
                address: Address::ZERO,
                data: inner,
            },
            block_number: Some(1234),
            ..Default::default()
        };

        let launch = launch_from_log(&log).unwrap();
        assert_eq!(launch.token_address, vibecat);
        assert!(launch.weth_is_token0);
        assert_eq!(launch.fee_tier, 10000);
        assert_eq!(launch.pool_address, format!("{pool:#x}"));
        assert_eq!(launch.launch_block, 1234);
    }

    #[test]
    fn launch_from_log_rejects_too_few_topics() {
        let log = Log {
            inner: alloy::primitives::Log {
                address: Address::ZERO,
                data: LogData::new_unchecked(vec![B256::ZERO], Bytes::new()),
            },
            ..Default::default()
        };
        assert!(launch_from_log(&log).is_none());
    }

    #[test]
    fn launch_from_log_rejects_wrong_topic0() {
        let weth: Address = WETH.parse().unwrap();
        let vibecat = "0x2355431b83b1a8e40172d099d90243d8d666b56b";
        let mut data = [0u8; 64];
        data[44..64].copy_from_slice(&[7u8; 20]);
        let log = Log {
            inner: alloy::primitives::Log {
                address: Address::ZERO,
                data: LogData::new_unchecked(
                    vec![
                        B256::from([1u8; 32]), // wrong event signature
                        weth.into_word(),
                        addr_word(vibecat),
                        fee_word(10000),
                    ],
                    Bytes::from(data.to_vec()),
                ),
            },
            ..Default::default()
        };
        assert!(launch_from_log(&log).is_none());
    }

    #[test]
    fn launch_from_log_rejects_short_data() {
        let weth: Address = WETH.parse().unwrap();
        let vibecat = "0x2355431b83b1a8e40172d099d90243d8d666b56b";
        // Valid 4 topics (correct topic0) but data shorter than 64 bytes.
        let log = Log {
            inner: alloy::primitives::Log {
                address: Address::ZERO,
                data: LogData::new_unchecked(
                    vec![
                        POOL_CREATED_TOPIC0,
                        weth.into_word(),
                        addr_word(vibecat),
                        fee_word(10000),
                    ],
                    Bytes::from(vec![0u8; 32]),
                ),
            },
            ..Default::default()
        };
        assert!(launch_from_log(&log).is_none());
    }
}
