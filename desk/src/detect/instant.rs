use crate::feed::FeedTx;
use alloy::primitives::{keccak256, Address, Bytes, B256, I256, U256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::rpc::types::{Log, TransactionReceipt};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::time::{sleep, Duration};

pub const INITIALIZE_TOPIC0: B256 =
    alloy::primitives::b256!("dd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438");

pub const MULTICALL3: Address =
    alloy::primitives::address!("0xca11bde05977b3631167028862be2a173976ca11");

pub const INSTANT_LP_FEE: u32 = 2_500;
pub const INSTANT_TICK_SPACING: i32 = 25;
const MAX_DECODE_DEPTH: u8 = 3;

sol! {
    struct Distribution {
        address strategy;
        uint128 amount;
        bytes configData;
    }

    function multicall(bytes[] data);
    function distributeToken(address token, Distribution distribution, bytes32 salt);

    struct Call {
        address target;
        bytes callData;
    }

    struct Call3 {
        address target;
        bool allowFailure;
        bytes callData;
    }

    struct Call3Value {
        address target;
        bool allowFailure;
        uint256 value;
        bytes callData;
    }

    function aggregate(Call[] calls);
    function tryAggregate(bool requireSuccess, Call[] calls);
    function aggregate3(Call3[] calls);
    function aggregate3Value(Call3Value[] calls);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolKey {
    pub currency0: Address,
    pub currency1: Address,
    pub fee: u32,
    pub tick_spacing: i32,
    pub hooks: Address,
}

impl PoolKey {
    pub fn derive_pool_id(&self) -> Option<B256> {
        let mut buf = Vec::with_capacity(32 * 5);
        buf.extend_from_slice(self.currency0.into_word().as_slice());
        buf.extend_from_slice(self.currency1.into_word().as_slice());
        buf.extend_from_slice(&U256::from(self.fee).to_be_bytes::<32>());
        let tick_word = I256::try_from(self.tick_spacing).ok()?;
        buf.extend_from_slice(&tick_word.to_be_bytes::<32>());
        buf.extend_from_slice(self.hooks.into_word().as_slice());
        Some(keccak256(buf))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstantResolve {
    Calldata,
    Receipt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstantLaunch {
    pub token: Address,
    pub pool_key: PoolKey,
    pub pool_id: B256,
    pub launcher_tx: B256,
    pub sender: Address,
    pub resolved_from: InstantResolve,
}

pub fn looks_like_instant(tx: &FeedTx, launcher: Address, strategy: Address) -> bool {
    if tx.to == Some(launcher) {
        return true;
    }
    let input = tx.input.as_ref();
    let embedded =
        contains_address_bytes(input, launcher) || contains_address_bytes(input, strategy);
    if !embedded {
        return false;
    }
    tx.to == Some(MULTICALL3) || tx.to.is_none()
}

pub fn decode_initialize_log(log: &Log) -> Option<(B256, PoolKey)> {
    let topics = log.topics();
    if topics.len() < 4 || topics[0] != INITIALIZE_TOPIC0 {
        return None;
    }

    let pool_id = topics[1];
    let currency0 = Address::from_word(topics[2]);
    let currency1 = Address::from_word(topics[3]);
    let data = log.data().data.as_ref();
    if data.len() != 32 * 5 {
        return None;
    }

    let fee = u32::from_be_bytes(data[28..32].try_into().ok()?);
    let tick_spacing = i32::from_be_bytes(data[60..64].try_into().ok()?);
    let hooks = Address::from_slice(&data[76..96]);
    let key = PoolKey {
        currency0,
        currency1,
        fee,
        tick_spacing,
        hooks,
    };
    if key.derive_pool_id() != Some(pool_id) {
        return None;
    }
    Some((pool_id, key))
}

pub fn decode_instant_launch(
    tx: &FeedTx,
    launcher: Address,
    strategy: Address,
) -> Option<InstantLaunch> {
    decode_payload(tx.to, tx.input.as_ref(), tx, launcher, strategy, 0)
}

pub async fn resolve_instant_launch(
    rpc: &str,
    tx: &FeedTx,
    pool_manager: Address,
    launcher: Address,
    strategy: Address,
) -> Result<Option<InstantLaunch>> {
    const ATTEMPTS: usize = 8;
    const DELAY_MS: u64 = 250;

    if !looks_like_instant(tx, launcher, strategy) {
        return Ok(None);
    }

    let provider = ProviderBuilder::new().on_http(rpc.parse()?);
    let mut receipt = None;
    for attempt in 0..ATTEMPTS {
        if let Some(found) = provider.get_transaction_receipt(tx.tx_hash).await? {
            receipt = Some(found);
            break;
        }
        if attempt + 1 < ATTEMPTS {
            sleep(Duration::from_millis(DELAY_MS)).await;
        }
    }
    let Some(receipt) = receipt else {
        return Ok(None);
    };

    Ok(extract_instant_launch(tx, &receipt, pool_manager))
}

fn decode_payload(
    to: Option<Address>,
    input: &[u8],
    tx: &FeedTx,
    launcher: Address,
    strategy: Address,
    depth: u8,
) -> Option<InstantLaunch> {
    if depth > MAX_DECODE_DEPTH {
        return None;
    }
    let to = to?;
    if to == launcher {
        return decode_launcher_input(input, tx, launcher, strategy, depth);
    }
    if to == MULTICALL3 {
        return decode_multicall3(input, tx, launcher, strategy, depth);
    }
    None
}

fn decode_launcher_input(
    input: &[u8],
    tx: &FeedTx,
    launcher: Address,
    strategy: Address,
    depth: u8,
) -> Option<InstantLaunch> {
    if input.len() < 4 {
        return None;
    }
    if input[..4] == multicallCall::SELECTOR {
        let decoded = multicallCall::abi_decode(input, false).ok()?;
        for inner in decoded.data {
            if let Some(launch) =
                decode_launcher_input(inner.as_ref(), tx, launcher, strategy, depth + 1)
            {
                return Some(launch);
            }
        }
        return None;
    }
    if input[..4] == distributeTokenCall::SELECTOR {
        let decoded = distributeTokenCall::abi_decode(input, false).ok()?;
        return launch_from_distribute(decoded.token, decoded.distribution.strategy, tx, strategy);
    }
    None
}

fn decode_multicall3(
    input: &[u8],
    tx: &FeedTx,
    launcher: Address,
    strategy: Address,
    depth: u8,
) -> Option<InstantLaunch> {
    if input.len() < 4 {
        return None;
    }
    if input[..4] == aggregate3Call::SELECTOR {
        let decoded = aggregate3Call::abi_decode(input, false).ok()?;
        return scan_multicall3_targets(
            decoded
                .calls
                .into_iter()
                .map(|call| (call.target, call.callData)),
            tx,
            launcher,
            strategy,
            depth,
        );
    }
    if input[..4] == aggregate3ValueCall::SELECTOR {
        let decoded = aggregate3ValueCall::abi_decode(input, false).ok()?;
        return scan_multicall3_targets(
            decoded
                .calls
                .into_iter()
                .map(|call| (call.target, call.callData)),
            tx,
            launcher,
            strategy,
            depth,
        );
    }
    if input[..4] == aggregateCall::SELECTOR {
        let decoded = aggregateCall::abi_decode(input, false).ok()?;
        return scan_multicall3_targets(
            decoded
                .calls
                .into_iter()
                .map(|call| (call.target, call.callData)),
            tx,
            launcher,
            strategy,
            depth,
        );
    }
    if input[..4] == tryAggregateCall::SELECTOR {
        let decoded = tryAggregateCall::abi_decode(input, false).ok()?;
        return scan_multicall3_targets(
            decoded
                .calls
                .into_iter()
                .map(|call| (call.target, call.callData)),
            tx,
            launcher,
            strategy,
            depth,
        );
    }
    None
}

fn scan_multicall3_targets(
    calls: impl Iterator<Item = (Address, Bytes)>,
    tx: &FeedTx,
    launcher: Address,
    strategy: Address,
    depth: u8,
) -> Option<InstantLaunch> {
    for (target, call_data) in calls {
        if let Some(launch) = decode_payload(
            Some(target),
            call_data.as_ref(),
            tx,
            launcher,
            strategy,
            depth + 1,
        ) {
            return Some(launch);
        }
    }
    None
}

fn launch_from_distribute(
    token: Address,
    dist_strategy: Address,
    tx: &FeedTx,
    strategy: Address,
) -> Option<InstantLaunch> {
    if dist_strategy != strategy {
        return None;
    }
    let (token, pool_key, pool_id) = instant_pool_key_for_token(token)?;
    Some(InstantLaunch {
        token,
        pool_key,
        pool_id,
        launcher_tx: tx.tx_hash,
        sender: tx.from,
        resolved_from: InstantResolve::Calldata,
    })
}

fn instant_pool_key_for_token(token: Address) -> Option<(Address, PoolKey, B256)> {
    if token.is_zero() {
        return None;
    }
    let pool_key = PoolKey {
        currency0: Address::ZERO,
        currency1: token,
        fee: INSTANT_LP_FEE,
        tick_spacing: INSTANT_TICK_SPACING,
        hooks: Address::ZERO,
    };
    let pool_id = pool_key.derive_pool_id()?;
    Some((token, pool_key, pool_id))
}

fn extract_instant_launch(
    tx: &FeedTx,
    receipt: &TransactionReceipt,
    pool_manager: Address,
) -> Option<InstantLaunch> {
    for log in receipt.inner.logs() {
        if log.inner.address != pool_manager {
            continue;
        }
        let Some((pool_id, pool_key)) = decode_initialize_log(log) else {
            continue;
        };
        let token = token_from_pool_key(&pool_key)?;
        return Some(InstantLaunch {
            token,
            pool_key,
            pool_id,
            launcher_tx: tx.tx_hash,
            sender: tx.from,
            resolved_from: InstantResolve::Receipt,
        });
    }
    None
}

fn token_from_pool_key(pool_key: &PoolKey) -> Option<Address> {
    match (pool_key.currency0.is_zero(), pool_key.currency1.is_zero()) {
        (true, false) => Some(pool_key.currency1),
        (false, true) => Some(pool_key.currency0),
        _ => None,
    }
}

fn contains_address_bytes(haystack: &[u8], needle: Address) -> bool {
    haystack
        .windows(Address::len_bytes())
        .any(|window| window == needle.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{bytes, Bytes, B256, U256};

    const HOODIE: Address =
        alloy::primitives::address!("0x68dd95fcb55c9b1382bcf5569254e6a1d5fc4935");
    const HOODIE_POOL: B256 = alloy::primitives::b256!(
        "90da566fe1fe5177e60c03b5dd0ee90e73fe99fb3b5f03a4f12465347775cc66"
    );
    const LAUNCHER: Address =
        alloy::primitives::address!("0x0000ffffbe8efe702c8703ae3477ff5de3d319c0");
    const STRATEGY: Address =
        alloy::primitives::address!("0x23f8209572b4a1c2ad88a42749e830791fb027f1");

    fn feed(to: Address, input: Bytes) -> FeedTx {
        FeedTx {
            tx_hash: B256::from([0x1e; 32]),
            from: Address::from([0x53; 20]),
            to: Some(to),
            input,
            value: U256::from(132_300_447_144_484_263u128),
            timestamp: None,
        }
    }

    fn hoodie_input() -> Bytes {
        fixture_input("hoodie_launch_input.hex")
    }

    fn fixture_input(name: &str) -> Bytes {
        let hex = match name {
            "hoodie_launch_input.hex" => include_str!("testdata/hoodie_launch_input.hex"),
            "prime_launch_input.hex" => include_str!("testdata/prime_launch_input.hex"),
            "hoodgame_launch_input.hex" => include_str!("testdata/hoodgame_launch_input.hex"),
            "mythic_launch_input.hex" => include_str!("testdata/mythic_launch_input.hex"),
            "dogezill_launch_input.hex" => include_str!("testdata/dogezill_launch_input.hex"),
            other => panic!("unknown fixture {other}"),
        }
        .trim();
        let raw = hex.strip_prefix("0x").unwrap_or(hex);
        Bytes::from(hex::decode(raw).unwrap_or_else(|_| panic!("{name} hex")))
    }

    fn synthetic_distribute(token: Address, strategy: Address) -> Bytes {
        Bytes::from(
            distributeTokenCall {
                token,
                distribution: Distribution {
                    strategy,
                    amount: 1_000_000_000_000_000_000_000_000_000,
                    configData: bytes!(
                        "00000000000000000000000053143983b47235762ff4ac34ada4ebfafaa9746f"
                    ),
                },
                salt: B256::ZERO,
            }
            .abi_encode(),
        )
    }

    fn synthetic_launcher_multicall(token: Address, strategy: Address) -> Bytes {
        Bytes::from(
            multicallCall {
                data: vec![synthetic_distribute(token, strategy)],
            }
            .abi_encode(),
        )
    }

    #[test]
    fn hoodie_calldata_decodes_token_and_pool_id() {
        let tx = feed(LAUNCHER, hoodie_input());
        let launch = decode_instant_launch(&tx, LAUNCHER, STRATEGY).expect("hoodie decode");
        assert_eq!(launch.token, HOODIE);
        assert_eq!(launch.pool_id, HOODIE_POOL);
        assert_eq!(launch.pool_key.fee, INSTANT_LP_FEE);
        assert_eq!(launch.pool_key.tick_spacing, INSTANT_TICK_SPACING);
        assert_eq!(launch.pool_key.currency0, Address::ZERO);
        assert_eq!(launch.pool_key.currency1, HOODIE);
        assert_eq!(launch.resolved_from, InstantResolve::Calldata);
    }

    #[test]
    fn last_five_instant_launches_decode_from_calldata() {
        let cases = [
            (
                "PRIME",
                "prime_launch_input.hex",
                alloy::primitives::address!("0x4f33b1124ecafcc75ee45670eab9f8fec3e2bd44"),
            ),
            (
                "HOODGAME",
                "hoodgame_launch_input.hex",
                alloy::primitives::address!("0x639c05c3caf3ee0496307bb0ebc3778c66cbc4d5"),
            ),
            (
                "MYTHIC",
                "mythic_launch_input.hex",
                alloy::primitives::address!("0x7afd980b17e03db95127106458db4b685bde4152"),
            ),
            (
                "DOGEZILL",
                "dogezill_launch_input.hex",
                alloy::primitives::address!("0xbaf83f1a1774bb3f24779e9dddc6a80fa9250045"),
            ),
            ("HOODIE", "hoodie_launch_input.hex", HOODIE),
        ];
        for (name, fixture, token) in cases {
            let tx = feed(LAUNCHER, fixture_input(fixture));
            let launch = decode_instant_launch(&tx, LAUNCHER, STRATEGY)
                .unwrap_or_else(|| panic!("{name} decode failed"));
            assert_eq!(launch.token, token, "{name} token");
            assert_eq!(launch.pool_key.currency0, Address::ZERO, "{name} currency0");
            assert_eq!(launch.pool_key.currency1, token, "{name} currency1");
            assert_eq!(launch.pool_key.fee, INSTANT_LP_FEE, "{name} fee");
            assert_eq!(
                launch.pool_key.tick_spacing, INSTANT_TICK_SPACING,
                "{name} tick"
            );
            assert_eq!(
                launch.resolved_from,
                InstantResolve::Calldata,
                "{name} resolve"
            );
            assert_eq!(
                launch.pool_id,
                launch.pool_key.derive_pool_id().expect("pool id"),
                "{name} pool id"
            );
        }
    }

    #[test]
    fn synthetic_multicall_distribute_token_decodes() {
        let tx = feed(LAUNCHER, synthetic_launcher_multicall(HOODIE, STRATEGY));
        let launch = decode_instant_launch(&tx, LAUNCHER, STRATEGY).expect("synthetic decode");
        assert_eq!(launch.token, HOODIE);
        assert_eq!(launch.pool_id, HOODIE_POOL);
    }

    #[test]
    fn multicall3_wrapper_around_launcher_multicall_decodes() {
        let inner = hoodie_input();
        let wrapped = Bytes::from(
            aggregate3Call {
                calls: vec![Call3 {
                    target: LAUNCHER,
                    allowFailure: false,
                    callData: inner,
                }],
            }
            .abi_encode(),
        );
        let tx = feed(MULTICALL3, wrapped);
        let launch = decode_instant_launch(&tx, LAUNCHER, STRATEGY).expect("multicall3 decode");
        assert_eq!(launch.token, HOODIE);
        assert_eq!(launch.pool_id, HOODIE_POOL);
    }

    #[test]
    fn wrong_strategy_is_rejected() {
        let other = Address::from([0xad; 20]);
        let tx = feed(LAUNCHER, synthetic_launcher_multicall(HOODIE, other));
        assert!(decode_instant_launch(&tx, LAUNCHER, STRATEGY).is_none());
    }

    #[test]
    fn malformed_and_non_instant_inputs_are_rejected() {
        let truncated = feed(LAUNCHER, Bytes::from(vec![0xac, 0x96, 0x50]));
        assert!(decode_instant_launch(&truncated, LAUNCHER, STRATEGY).is_none());

        let random = feed(
            Address::from([0x11; 20]),
            Bytes::from(vec![0xde, 0xad, 0xbe, 0xef]),
        );
        assert!(decode_instant_launch(&random, LAUNCHER, STRATEGY).is_none());

        let create_only = feed(LAUNCHER, Bytes::from(vec![0xde, 0xc1, 0x4b, 0xe1, 0x00]));
        assert!(decode_instant_launch(&create_only, LAUNCHER, STRATEGY).is_none());
    }

    #[test]
    fn zero_token_is_rejected() {
        let tx = feed(
            LAUNCHER,
            synthetic_launcher_multicall(Address::ZERO, STRATEGY),
        );
        assert!(decode_instant_launch(&tx, LAUNCHER, STRATEGY).is_none());
    }
}
