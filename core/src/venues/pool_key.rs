//! Uniswap V4 `PoolKey` — the generic discovery/verification primitive the
//! 2026-07-26 V4 copytrade plan's Phase 0 is built around (§4.1/§2.2).
//!
//! A `PoolId` alone (the `bytes32` V4 addresses pools by) is useless for
//! trading: you need the full key to call `PoolManager.swap`. This module's
//! [`PoolKey::derive_pool_id`] is the anti-hardcode check that lets us trust
//! a `PoolKey` from *any* source (an `Initialize` log, the registry, even
//! untrusted router calldata) — a key that doesn't reproduce the `PoolId` we
//! actually observed on-chain is discarded, never traded. Verified against a
//! live Robinhood Chain pool (CARCAT, block 19959448) 2026-07-26:
//! `keccak256(abi.encode(currency0, currency1, fee, tickSpacing, hooks))`
//! reproduces `0x2c343fdc…cb03` byte-for-byte.

use alloy::eips::BlockNumberOrTag;
use alloy::primitives::{b256, keccak256, Address, B256, I256, U256};
use alloy::providers::Provider;
use alloy::rpc::types::{Filter, Log};
use alloy::sol;
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// `PoolManager.Initialize` topic0 (§2.2) — confirmed against a live
/// `Initialize` log for the reference pool in Phase 0 (see
/// `core/tests/v4_phase0.rs`).
pub const INITIALIZE_TOPIC0: B256 =
    b256!("dd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438");

/// Parses `Config::v4_pool_manager` into an `Address`, or `None` if unset/
/// unparseable. Shared by `copytrade::watcher` (route confidence promotion,
/// 2026-07-26 plan §3) and `venues::indexer` (which address to subscribe/
/// backfill against). Deliberately lenient (never panics on a bad env var):
/// an unset/bad `V4_POOL_MANAGER` just disables V4-specific behavior, not a
/// boot failure.
pub fn parse_pool_manager(cfg: &crate::config::Config) -> Option<Address> {
    if cfg.v4_pool_manager.trim().is_empty() {
        return None;
    }
    match cfg.v4_pool_manager.trim().parse::<Address>() {
        Ok(a) => Some(a),
        Err(e) => {
            tracing::warn!(?e, v4_pool_manager = %cfg.v4_pool_manager, "V4_POOL_MANAGER is set but not a valid address");
            None
        }
    }
}

/// The complete identity of a V4 pool, as emitted by `PoolManager.Initialize`
/// (§2.2) — everything `PoolManager.swap`/`unlock` needs to trade it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolKey {
    /// Lowercase hex. `0x0000…0000` means native ETH (§2.3 — NOT rare: 612
    /// of 1385 recent pools on this chain quote native, not WETH).
    pub currency0: String,
    pub currency1: String,
    /// `0x800000` (8_388_608) is the dynamic-fee flag — the static value is
    /// meaningless for those pools; the real fee must be measured (§2.4/§5).
    pub fee: u32,
    pub tick_spacing: i32,
    /// Lowercase hex. `0x0000…0000` means no hook.
    pub hooks: String,
}

impl PoolKey {
    /// `PoolId == keccak256(abi.encode(currency0, currency1, fee,
    /// tickSpacing, hooks))` — each field left-padded to a 32-byte ABI word,
    /// concatenated, hashed. Matches upstream V4 core's `PoolId.toId`
    /// (confirmed against live chain data in Phase 0, see module doc).
    pub fn derive_pool_id(&self) -> Option<B256> {
        let currency0: Address = self.currency0.parse().ok()?;
        let currency1: Address = self.currency1.parse().ok()?;
        let hooks: Address = self.hooks.parse().ok()?;

        let mut buf = Vec::with_capacity(32 * 5);
        buf.extend_from_slice(currency0.into_word().as_slice());
        buf.extend_from_slice(currency1.into_word().as_slice());
        buf.extend_from_slice(&U256::from(self.fee).to_be_bytes::<32>());
        // `tickSpacing` is `int24`; ABI-encode as a sign-extended 32-byte
        // word exactly like `abi.encode(int24)` would (two's-complement for
        // negatives, via `I256`).
        let tick_word = I256::try_from(self.tick_spacing).ok()?;
        buf.extend_from_slice(&tick_word.to_be_bytes::<32>());
        buf.extend_from_slice(hooks.into_word().as_slice());

        Some(keccak256(&buf))
    }

    /// The anti-hardcode check (§4.1): `candidate_pool_id` is whatever the
    /// evidence (a `Swap`/`Initialize` log's `topics[1]`) actually observed
    /// on-chain. A `PoolKey` that fails this is discarded, never traded —
    /// this is what makes it safe to accept keys from untrusted sources.
    pub fn verify(&self, candidate_pool_id: B256) -> bool {
        self.derive_pool_id() == Some(candidate_pool_id)
    }

    /// Which side of this pool is native ETH or (wrapped) WETH, for a
    /// `weth_price_from_sqrt_price_x96`-style price conversion — `None` if
    /// neither currency is native/WETH (a token-token pool, out of scope for
    /// every mark/sim path in this plan) or a currency string fails to
    /// parse. Shared by `venues::quote::v4_mark_price` and
    /// `execution::{paper,v4_paper}`'s V4 sell-pricing/mark logic so this
    /// "is it the native/WETH side" judgment call is made exactly once.
    pub fn weth_is_currency0(&self) -> Option<bool> {
        let weth: Address = crate::detector::WETH.parse().ok()?;
        let is_weth_side = |s: &str| {
            s.parse::<Address>()
                .map(|a| a == weth || a.is_zero())
                .unwrap_or(false)
        };
        let c0 = is_weth_side(&self.currency0);
        let c1 = is_weth_side(&self.currency1);
        if c0 {
            Some(true)
        } else if c1 {
            Some(false)
        } else {
            None
        }
    }

    /// Whether `token` is one of this pool's two currencies.
    ///
    /// A `PoolId` proves a pool exists; it says nothing about *which* token
    /// that pool trades. Since a `PoolId` is all a `PoolManager.Swap` log
    /// carries, every path that pairs a V4 pool with a specific token has to
    /// check this explicitly. Skipping it is what let position #789 open on a
    /// pool that shared no currency with the token it claimed to hold (see
    /// `docs/BUGS.md` #10).
    pub fn contains(&self, token: Address) -> bool {
        let is = |s: &str| s.parse::<Address>().map(|a| a == token).unwrap_or(false);
        is(&self.currency0) || is(&self.currency1)
    }
}

/// V4 hook permission bits, per upstream `Hooks.sol` (`v4-core`). Only bits
/// 0-13 are meaningful — `Hooks.sol`'s `ALL_HOOK_MASK` is `0x3FFF` (14
/// bits). Any higher bit in a hook address (e.g. bit 14, observed on the
/// reference hook `0x31200554…60CC`, §2.6) is NOT a permission flag; hook
/// addresses are vanity-mined to have the *low* 14 bits match desired
/// permissions, and everything above that is incidental/arbitrary from the
/// mining process, not a flag this or any V4 deployment reads.
pub mod hook_flags {
    pub const BEFORE_INITIALIZE: u16 = 1 << 13;
    pub const AFTER_INITIALIZE: u16 = 1 << 12;
    pub const BEFORE_ADD_LIQUIDITY: u16 = 1 << 11;
    pub const AFTER_ADD_LIQUIDITY: u16 = 1 << 10;
    pub const BEFORE_REMOVE_LIQUIDITY: u16 = 1 << 9;
    pub const AFTER_REMOVE_LIQUIDITY: u16 = 1 << 8;
    pub const BEFORE_SWAP: u16 = 1 << 7;
    pub const AFTER_SWAP: u16 = 1 << 6;
    pub const BEFORE_DONATE: u16 = 1 << 5;
    pub const AFTER_DONATE: u16 = 1 << 4;
    pub const BEFORE_SWAP_RETURNS_DELTA: u16 = 1 << 3;
    pub const AFTER_SWAP_RETURNS_DELTA: u16 = 1 << 2;
    pub const AFTER_ADD_LIQUIDITY_RETURNS_DELTA: u16 = 1 << 1;
    pub const AFTER_REMOVE_LIQUIDITY_RETURNS_DELTA: u16 = 1 << 0;

    /// Bits 0-13. Anything a hook address sets above this is not a flag.
    pub const ALL_HOOK_MASK: u16 = 0x3FFF;
}

/// Layer-1 static hook risk classification (§5) — free, no RPC. Only the
/// `*_RETURNS_DELTA` flags matter for risk: they're what let a hook rewrite
/// swap amounts arbitrarily, which is the one thing a caller-supplied
/// `minOut` (§4.3) cannot defend against on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookRisk {
    /// `hooks == address(0)` — no hook at all.
    None,
    /// A hook is present but holds neither `*_RETURNS_DELTA` flag — it
    /// cannot rewrite swap amounts.
    CannotRewriteAmounts,
    /// Holds `BEFORE_SWAP_RETURNS_DELTA` and/or `AFTER_SWAP_RETURNS_DELTA` —
    /// can arbitrarily tax the swap; requires Layer 3 (simulation) proof
    /// before it's tradable (§5).
    CanRewriteAmounts,
}

/// Classify a hook address's risk from its low 14 bits alone. `hooks_addr`
/// is expected as lowercase hex (`RouteDescriptor`/`PoolKey`'s convention);
/// unparseable input classifies as [`HookRisk::CanRewriteAmounts`] (fail
/// closed — treat unknown as the riskiest case).
pub fn classify_hook(hooks_addr: &str) -> HookRisk {
    let Ok(addr) = hooks_addr.parse::<Address>() else {
        return HookRisk::CanRewriteAmounts;
    };
    if addr.is_zero() {
        return HookRisk::None;
    }
    let low16 = u16::from_be_bytes(addr.into_array()[18..20].try_into().expect("2-byte slice"));
    let masked = low16 & hook_flags::ALL_HOOK_MASK;
    if masked & (hook_flags::BEFORE_SWAP_RETURNS_DELTA | hook_flags::AFTER_SWAP_RETURNS_DELTA) != 0
    {
        HookRisk::CanRewriteAmounts
    } else {
        HookRisk::CannotRewriteAmounts
    }
}

/// Decode a `PoolKey` from a raw `PoolManager.Initialize` log (§2.2's ABI:
/// `id` (topics[1]), `currency0`/`currency1` (topics[2]/[3]), then
/// `fee`/`tickSpacing`/`hooks`/`sqrtPriceX96`/`tick` as five 32-byte data
/// words). Returns `None` on any shape mismatch (wrong topic0, too few
/// topics, short data) — never panics on malformed input, since this is
/// receiving log data over RPC. Does NOT verify the key against the
/// `PoolId` — callers must call [`PoolKey::verify`] before trusting it.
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

    Some((
        pool_id,
        PoolKey {
            currency0: format!("{currency0:#x}"),
            currency1: format!("{currency1:#x}"),
            fee,
            tick_spacing,
            hooks: format!("{hooks:#x}"),
        },
    ))
}

/// Resolution tier 3 (plan §4.1): one `eth_getLogs` call for `Initialize`
/// logs filtered by `topics[1] = pool_id` on the configured `PoolManager` —
/// returns the complete `PoolKey`, already verified against `pool_id`
/// before being handed back (a key that fails verification is treated as
/// "not found", never returned). Only reached on a cache/registry miss;
/// callers should persist the result (`Store::upsert_v4_pool`) so this RPC
/// is never repeated for the same pool.
///
/// The block range MUST be set explicitly. `eth_getLogs` defaults both
/// `fromBlock` and `toBlock` to `latest`, so a filter that omits them
/// searches exactly one block — the head — and can only ever find a pool
/// initialized in that very block. Production ran that way until
/// 2026-07-27 and this fallback never resolved a single key (0 of 18
/// leader-traded pools; the same filter with an explicit range resolved 18
/// of 18). A pool's `Initialize` can be arbitrarily far back — observed as
/// early as block 1.79M against a 20.6M head — and `topics[1]` pins the
/// result to one log, so scanning from genesis is both necessary and cheap
/// (~1.7s, one matching log) rather than something to chunk.
pub async fn fetch_pool_key(
    rpc: &str,
    pool_manager: Address,
    pool_id: B256,
) -> Result<Option<(PoolKey, u64)>> {
    let provider = crate::chain::http_provider(rpc)?;
    let logs = provider
        .get_logs(&initialize_filter(pool_manager, pool_id))
        .await?;
    for log in &logs {
        if let Some((decoded_id, key)) = decode_initialize_log(log) {
            if decoded_id == pool_id && key.verify(pool_id) {
                return Ok(Some((key, log.block_number.unwrap_or_default())));
            }
        }
    }
    Ok(None)
}

/// The `Initialize` filter [`fetch_pool_key`] issues. Split out so the block
/// range is directly testable — an unbounded version of this filter was the
/// 2026-07-27 bug, and it is not visible in any way at the call site.
fn initialize_filter(pool_manager: Address, pool_id: B256) -> Filter {
    Filter::new()
        .address(pool_manager)
        .event_signature(INITIALIZE_TOPIC0)
        .topic1(pool_id)
        .from_block(BlockNumberOrTag::Earliest)
        .to_block(BlockNumberOrTag::Latest)
}

sol! {
    #[sol(rpc)]
    contract IExtsload {
        function extsload(bytes32 slot) external view returns (bytes32);
    }
}

/// `StateLibrary`'s `POOLS_SLOT` — the base slot V4's `pools` mapping lives
/// at in `PoolManager` storage. Confirmed live in Phase 0 (§4.2): `extsload`
/// at `keccak256(abi.encode(poolId, POOLS_SLOT))` reproduced the reference
/// pool's exact `sqrtPriceX96`/`tick`/`lpFee` at a known block.
const POOLS_SLOT: u64 = 6;

/// The pool's `slot0` — packed `sqrtPriceX96` (bits 0-159) / `tick` (bits
/// 160-183) / `protocolFee` (184-207) / `lpFee` (208-231), per upstream
/// `StateLibrary`. Only `sqrtPriceX96` is needed for a Layer B mark price
/// today; the rest is kept for future use (e.g. reconciling `lpFee` against
/// a dynamic-fee pool's `Swap.fee`, §2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot0 {
    pub sqrt_price_x96: U256,
    pub tick: i32,
    pub protocol_fee: u32,
    pub lp_fee: u32,
}

fn pool_state_slot0_slot(pool_id: B256) -> B256 {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(pool_id.as_slice());
    buf.extend_from_slice(&U256::from(POOLS_SLOT).to_be_bytes::<32>());
    keccak256(&buf)
}

fn decode_slot0(word: B256) -> Slot0 {
    let v: U256 = U256::from_be_bytes(word.0);
    let mask160: U256 = (U256::from(1u8) << 160) - U256::from(1u8);
    let mask24: U256 = U256::from(0x00FF_FFFFu32);
    let sqrt_price_x96 = v & mask160;
    let tick_raw: U256 = (v >> 160) & mask24;
    let mut tick = tick_raw.to::<u32>() as i32;
    if tick_raw.bit(23) {
        tick -= 1 << 24; // sign-extend the packed int24
    }
    let protocol_fee_raw: U256 = (v >> 184) & mask24;
    let lp_fee_raw: U256 = (v >> 208) & mask24;
    let protocol_fee = protocol_fee_raw.to::<u32>();
    let lp_fee = lp_fee_raw.to::<u32>();
    Slot0 {
        sqrt_price_x96,
        tick,
        protocol_fee,
        lp_fee,
    }
}

/// Live `slot0` read via `PoolManager.extsload` — no `StateView` periphery
/// dependency needed (confirmed in Phase 0; see module doc + `POOLS_SLOT`).
pub async fn read_slot0(rpc: &str, pool_manager: Address, pool_id: B256) -> Result<Slot0> {
    let provider = crate::chain::http_provider(rpc)?;
    let contract = IExtsload::new(pool_manager, &provider);
    let slot = pool_state_slot0_slot(pool_id);
    let word = contract.extsload(slot).call().await?._0;
    Ok(decode_slot0(word))
}

/// `0x800000` (8_388_608) — V4's dynamic-fee flag (§2.4). The static `fee`
/// field is meaningless for a pool with this flag; its real fee can only be
/// measured by simulation (§5 Layer 3), never statically rejected/allowed.
pub const DYNAMIC_FEE_FLAG: u32 = 0x0080_0000;

/// Default static-fee hard-reject ceiling: 5% (500_000 in the same
/// hundredths-of-a-bip units as `PoolKey::fee`; `1_000_000` == 100%),
/// per plan §5's illustrative threshold. Kills the 95-99.8% honeypot-shaped
/// pools outright while leaving every normal tier (including 1%) alone.
/// Overridable — see open question §10.4 (whether these pools ever appear
/// in real leader flow, which would tune this).
pub const DEFAULT_FEE_CEILING: u32 = 50_000;

/// Static Layer-1 fee classification (§5): `Some("v4_fee_ceiling")` iff the
/// pool has a static fee (not the dynamic-fee flag) exceeding `ceiling`.
/// Dynamic-fee pools always return `None` here — they're neither allowed
/// nor rejected by this check; only a Layer-3 simulation can classify them.
pub fn fee_ceiling_reason(fee: u32, ceiling: u32) -> Option<&'static str> {
    if fee == DYNAMIC_FEE_FLAG {
        return None;
    }
    if fee > ceiling {
        Some("v4_fee_ceiling")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference pool from the 2026-07-26 plan: CARCAT/native ETH,
    /// block 19959448 — `PoolId 0x2c343fdc…cb03` verified live against
    /// `keccak256(abi.encode(...))` in Phase 0 research (this test pins
    /// that live result so a future regression is caught offline).
    fn reference_pool_key() -> PoolKey {
        PoolKey {
            currency0: "0x0000000000000000000000000000000000000000".to_string(),
            currency1: "0xf12d7850fdfacb3aef433b96a76774a62353cccc".to_string(),
            fee: 0,
            tick_spacing: 200,
            hooks: "0x31200554eca1eff6d130dbec7975afa1234b60cc".to_string(),
        }
    }

    #[test]
    fn derives_the_observed_reference_pool_id() {
        let key = reference_pool_key();
        let expected: B256 = "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03"
            .parse()
            .unwrap();
        assert_eq!(key.derive_pool_id(), Some(expected));
        assert!(key.verify(expected));
    }

    /// The check that position #789 was missing (`docs/BUGS.md` #10): the pool
    /// it opened against shared no currency with the token it claimed to hold.
    #[test]
    fn contains_matches_only_the_pools_own_currencies() {
        let key = reference_pool_key();
        let carcat: Address = "0xf12d7850fdfacb3aef433b96a76774a62353cccc"
            .parse()
            .unwrap();
        assert!(key.contains(carcat), "currency1 must match");
        assert!(
            key.contains(Address::ZERO),
            "native ETH as currency0 must match"
        );
        // The token from #789, which traded on a different pool entirely.
        let unrelated: Address = "0x3970a2909efc8e2e1251de8a4f62d71638ba1e18"
            .parse()
            .unwrap();
        assert!(!key.contains(unrelated));
        // The hook is part of the key but is not a tradable currency.
        let hooks: Address = "0x31200554eca1eff6d130dbec7975afa1234b60cc"
            .parse()
            .unwrap();
        assert!(!key.contains(hooks));
    }

    #[test]
    fn verify_rejects_a_wrong_key() {
        let mut key = reference_pool_key();
        key.fee = 10_000; // tamper with one field
        let observed: B256 = "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03"
            .parse()
            .unwrap();
        assert!(!key.verify(observed));
    }

    /// Regression guard for the 2026-07-27 bug: the on-demand fallback built
    /// its filter without a block range. `eth_getLogs` defaults *both*
    /// `fromBlock` and `toBlock` to `latest`, so the filter searched exactly
    /// one block and the fallback resolved 0 of 18 leader-traded pools in
    /// production. Pools are routinely initialized millions of blocks before
    /// they are traded (observed: block 1.79M against a 20.6M head), so the
    /// range has to reach genesis.
    #[test]
    fn initialize_filter_spans_genesis_to_latest() {
        let filter = initialize_filter(Address::ZERO, B256::ZERO);
        assert_eq!(
            filter.block_option.get_from_block(),
            Some(&BlockNumberOrTag::Earliest),
            "fromBlock must be explicit; omitting it silently means `latest`"
        );
        assert_eq!(
            filter.block_option.get_to_block(),
            Some(&BlockNumberOrTag::Latest),
            "toBlock must be explicit for the same reason"
        );
    }

    #[test]
    fn classifies_reference_hook_as_able_to_rewrite_amounts() {
        // Low 16 bits 0x60CC: BEFORE_INITIALIZE, BEFORE_SWAP, AFTER_SWAP,
        // BEFORE_SWAP_RETURNS_DELTA, AFTER_SWAP_RETURNS_DELTA, plus a stray
        // bit 14 that is NOT part of the 14-bit flag mask (§2.6) and must
        // not affect classification.
        assert_eq!(
            classify_hook("0x31200554eca1eff6d130dbec7975afa1234b60cc"),
            HookRisk::CanRewriteAmounts
        );
    }

    #[test]
    fn classifies_zero_hook_as_none() {
        assert_eq!(
            classify_hook("0x0000000000000000000000000000000000000000"),
            HookRisk::None
        );
    }

    #[test]
    fn classifies_hook_without_return_delta_flags() {
        // BEFORE_SWAP only (bit 7 = 0x80) — present but cannot rewrite amounts.
        assert_eq!(
            classify_hook("0x0000000000000000000000000000000000000080"),
            HookRisk::CannotRewriteAmounts
        );
    }

    #[test]
    fn stray_bit_14_alone_does_not_trigger_return_delta_classification() {
        // Bit 14 set (0x4000) with nothing in the 0-13 mask: must classify
        // as if hookless-shaped (no recognized permission), not as risky —
        // proves bit 14 is excluded by ALL_HOOK_MASK.
        assert_eq!(
            classify_hook("0x0000000000000000000000000000000000004000"),
            HookRisk::CannotRewriteAmounts
        );
    }

    /// Raw `Initialize` log data for the reference pool (block 19959448,
    /// `core/tests/fixtures/v4/carcat_initialize_logs.json`) — pinned here
    /// so a decode regression is caught offline, independent of the
    /// fixture-file-based `core/tests/v4_phase0.rs` integration test.
    fn reference_initialize_log() -> Log {
        use alloy::primitives::{Bytes, LogData};
        let pool_id: B256 = "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03"
            .parse()
            .unwrap();
        let currency0 = Address::ZERO.into_word();
        let currency1: Address = "0xf12d7850fdfacb3aef433b96a76774a62353cccc"
            .parse()
            .unwrap();
        let data_hex = "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000c800000000000000000000000031200554eca1eff6d130dbec7975afa1234b60cc0000000000000000000000000000000000001936f8e4f6352b28000000000000000000000000000000000000000000000000000000000000000000000002ad64";
        let data = hex::decode(data_hex).unwrap();
        Log {
            inner: alloy::primitives::Log {
                address: "0x8366a39cc670b4001a1121b8f6a443a643e40951"
                    .parse()
                    .unwrap(),
                data: LogData::new_unchecked(
                    vec![INITIALIZE_TOPIC0, pool_id, currency0, currency1.into_word()],
                    Bytes::from(data),
                ),
            },
            ..Default::default()
        }
    }

    #[test]
    fn decodes_the_reference_initialize_log() {
        let (pool_id, key) = decode_initialize_log(&reference_initialize_log())
            .expect("should decode the reference Initialize log");
        assert_eq!(
            pool_id,
            "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03"
                .parse::<B256>()
                .unwrap()
        );
        assert_eq!(key, reference_pool_key());
        assert!(key.verify(pool_id));
    }

    #[test]
    fn decode_initialize_log_rejects_wrong_topic() {
        let mut log = reference_initialize_log();
        log.inner.data = alloy::primitives::LogData::new_unchecked(
            vec![B256::ZERO; 4],
            log.inner.data.data.clone(),
        );
        assert!(decode_initialize_log(&log).is_none());
    }

    #[test]
    fn slot0_roundtrips_the_reference_pools_live_state() {
        // Live-read via extsload at the reference tx's block (Phase 0,
        // 2026-07-26): 0x0000000000000000000275820000000000000c54e21fed698a95f8511363f0bd
        let word: B256 = "0x0000000000000000000275820000000000000c54e21fed698a95f8511363f0bd"
            .parse()
            .unwrap();
        let slot0 = decode_slot0(word);
        assert_eq!(
            slot0.sqrt_price_x96,
            U256::from(250114063105086032212882207535293u128)
        );
        assert_eq!(slot0.tick, 161154);
        assert_eq!(slot0.protocol_fee, 0);
        assert_eq!(slot0.lp_fee, 0);
    }

    #[test]
    fn fee_ceiling_rejects_static_fees_above_the_default_ceiling() {
        assert_eq!(
            fee_ceiling_reason(950_050, DEFAULT_FEE_CEILING),
            Some("v4_fee_ceiling")
        );
        assert_eq!(
            fee_ceiling_reason(998_112, DEFAULT_FEE_CEILING),
            Some("v4_fee_ceiling")
        );
    }

    #[test]
    fn fee_ceiling_allows_normal_static_tiers() {
        assert_eq!(fee_ceiling_reason(10_000, DEFAULT_FEE_CEILING), None); // 1%
        assert_eq!(fee_ceiling_reason(0, DEFAULT_FEE_CEILING), None); // the reference pool
    }

    #[test]
    fn fee_ceiling_never_rejects_the_dynamic_fee_flag() {
        assert_eq!(
            fee_ceiling_reason(DYNAMIC_FEE_FLAG, DEFAULT_FEE_CEILING),
            None
        );
    }
}
