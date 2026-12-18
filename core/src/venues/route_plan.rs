//! `RoutePlan` — the executable path model shared by every V4 execution
//! surface (simulation, live execution, and the sell leg).
//!
//! A `RouteDescriptor` answers "which venue and pool did this token trade
//! on". That is enough to record a sighting and not enough to trade: a
//! leader's buy can cross two pools on two venues, and `RadarSwapperV4`
//! takes an ordered `Hop[]`, not a pool. `RoutePlan` is that ordered path,
//! with two properties the descriptor cannot express.
//!
//! First, **contiguity is enforced here exactly as the contract enforces
//! it.** `RadarSwapperV4.unlockCallback` reverts `BrokenPath()` unless
//! `hop.tokenIn` equals the previous hop's `tokenOut` by exact address
//! identity, and native ETH (`address(0)`) is a different address from
//! WETH. A path this module accepts is a path the contract will not reject
//! for shape.
//!
//! Second, **the `PoolKey` a hop implies is rebuilt the way the contract
//! rebuilds it.** `_swapV4` sorts `tokenIn`/`tokenOut` by raw address value
//! to get `currency0`/`currency1`, then constructs the key from the hop's
//! `fee`/`tickSpacing`/`hooks`. [`PlanHop::implied_pool_key`] performs the
//! identical derivation, so [`RoutePlan::verify`] (Task 4) can prove the key
//! the contract will use reproduces the `PoolId` we actually observed
//! on-chain — the anti-hardcode invariant, applied to the bytes that will
//! really be executed rather than to a key that merely sat nearby.

use crate::venues::PoolKey;
use alloy::primitives::{keccak256, Address, B256};
use serde::{Deserialize, Serialize};

/// V4's sentinel for native ETH (`Currency.wrap(address(0))`). Distinct from
/// WETH everywhere in this module, because it is distinct on-chain.
pub const NATIVE: Address = Address::ZERO;

/// Longest linear path the executor will build. Every leader V4 route
/// observed in production so far is 1-2 hops (2026-07-26 plan §1.1, n=51);
/// 3 leaves headroom without letting a pathological receipt produce a path
/// whose gas and slippage nobody has ever validated. Longer paths are
/// rejected as [`PlanRejection::HopLimit`], never silently truncated.
pub const MAX_HOPS: usize = 3;

/// Which swap ABI a hop uses. V2 is deliberately absent: there is no audited
/// V2 leg in `RadarSwapperV4`, so a path crossing a V2 pair is rejected
/// ([`PlanRejection::UnsupportedVenue`]) rather than represented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HopVenue {
    V3,
    V4,
}

/// One hop of a linear route, in the exact shape `RadarSwapperV4`'s `Hop`
/// struct takes.
///
/// Addresses are `Address`, not the `String` that `PoolKey` uses. `PoolKey`
/// predates this module and its strings are a persistence detail; a hop is
/// compared, sorted, and hashed on the hot path, and every one of those
/// operations is a correctness trap on a hex string whose case nobody
/// normalized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanHop {
    pub venue: HopVenue,
    pub token_in: Address,
    pub token_out: Address,
    /// V4 only. `0x800000` is the dynamic-fee flag (see `pool_key::DYNAMIC_FEE_FLAG`).
    pub fee: Option<u32>,
    /// V4 only.
    pub tick_spacing: Option<i32>,
    /// V4 only. `0x0000…0000` means no hook.
    pub hooks: Option<Address>,
    /// V4 only: the `PoolId` observed in the leader's receipt, kept so
    /// [`RoutePlan::verify`] can prove the implied key reproduces it.
    pub pool_id: Option<B256>,
    /// V3 only: the pool contract this hop calls `swap` on.
    pub v3_pool: Option<Address>,
}

impl PlanHop {
    /// A V4 hop. `key` must already be verified against `pool_id` by its
    /// source; `None` if the key's currency/hook fields don't parse.
    pub fn v4(token_in: Address, token_out: Address, key: &PoolKey, pool_id: B256) -> Option<Self> {
        Some(Self {
            venue: HopVenue::V4,
            token_in,
            token_out,
            fee: Some(key.fee),
            tick_spacing: Some(key.tick_spacing),
            hooks: Some(key.hooks.parse().ok()?),
            pool_id: Some(pool_id),
            v3_pool: None,
        })
    }

    pub fn v3(token_in: Address, token_out: Address, pool: Address) -> Self {
        Self {
            venue: HopVenue::V3,
            token_in,
            token_out,
            fee: None,
            tick_spacing: None,
            hooks: None,
            pool_id: None,
            v3_pool: Some(pool),
        }
    }

    /// The same hop traded the other way. Used to build the sell path from
    /// the buy path without re-deriving anything from a receipt we no longer
    /// have.
    pub fn reversed(&self) -> Self {
        Self {
            token_in: self.token_out,
            token_out: self.token_in,
            ..self.clone()
        }
    }

    /// The `PoolKey` this hop implies, derived identically to
    /// `RadarSwapperV4._swapV4`: sort `tokenIn`/`tokenOut` by raw address
    /// value into `currency0`/`currency1`, then take `fee`/`tickSpacing`/
    /// `hooks` verbatim. `None` for a V3 hop or a V4 hop missing a field.
    ///
    /// Because the sort is direction-independent, the buy and sell legs of
    /// one pool imply the same key — which is what makes [`reversed`] safe.
    ///
    /// [`reversed`]: PlanHop::reversed
    pub fn implied_pool_key(&self) -> Option<PoolKey> {
        if self.venue != HopVenue::V4 {
            return None;
        }
        let (currency0, currency1) = if self.token_in < self.token_out {
            (self.token_in, self.token_out)
        } else {
            (self.token_out, self.token_in)
        };
        Some(PoolKey {
            currency0: format!("{currency0:#x}"),
            currency1: format!("{currency1:#x}"),
            fee: self.fee?,
            tick_spacing: self.tick_spacing?,
            hooks: format!("{:#x}", self.hooks?),
        })
    }
}

/// An ordered, contiguous, length-bounded path. Construct only via
/// [`RoutePlan::new`], which is what makes those three properties true of
/// every value of this type.
///
/// One exception, and it matters: `Deserialize` builds the struct directly
/// and therefore bypasses `new`. A plan read back from `leader_trades.
/// route_plan_json` has whatever shape was written, including shapes `new`
/// would have rejected if the row predates a validation change. Anything
/// that deserializes a plan and intends to *execute* it must call
/// [`RoutePlan::verify`] first, and must not assume contiguity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePlan {
    hops: Vec<PlanHop>,
}

impl RoutePlan {
    /// Validates shape only — non-empty, within [`MAX_HOPS`], and contiguous
    /// in the same sense `RadarSwapperV4.unlockCallback` requires. Proving
    /// the hops name real, observed pools is [`RoutePlan::verify`]'s job
    /// (Task 4).
    pub fn new(hops: Vec<PlanHop>) -> Result<Self, PlanRejection> {
        if hops.is_empty() {
            return Err(PlanRejection::NoSwaps);
        }
        if hops.len() > MAX_HOPS {
            return Err(PlanRejection::HopLimit);
        }
        if hops.windows(2).any(|w| w[0].token_out != w[1].token_in) {
            return Err(PlanRejection::BrokenPath);
        }
        Ok(Self { hops })
    }

    pub fn hops(&self) -> &[PlanHop] {
        &self.hops
    }

    pub fn hop_count(&self) -> usize {
        self.hops.len()
    }

    /// What the swapper must hold a float of to run this plan.
    pub fn input_currency(&self) -> Address {
        self.hops[0].token_in
    }

    /// What the plan ends holding.
    pub fn output_token(&self) -> Address {
        self.hops[self.hops.len() - 1].token_out
    }

    /// The exit path for a position entered on this plan. Reversing a
    /// contiguous path yields a contiguous path, so this cannot fail.
    pub fn reversed(&self) -> Self {
        Self {
            hops: self.hops.iter().rev().map(PlanHop::reversed).collect(),
        }
    }

    /// A stable identity for "this exact path, in this exact direction".
    /// Direction is included (via `token_in`/`token_out`) so a buy and its
    /// matching sell never collide, which later plans rely on for
    /// idempotency keys and for detecting that a route drifted between the
    /// decision and the broadcast.
    pub fn plan_hash(&self) -> B256 {
        let mut buf = Vec::with_capacity(self.hops.len() * 32 * 4);
        for hop in &self.hops {
            buf.push(match hop.venue {
                HopVenue::V3 => 3u8,
                HopVenue::V4 => 4u8,
            });
            buf.extend_from_slice(hop.token_in.into_word().as_slice());
            buf.extend_from_slice(hop.token_out.into_word().as_slice());
            match hop.venue {
                HopVenue::V4 => {
                    buf.extend_from_slice(&hop.fee.unwrap_or_default().to_be_bytes());
                    buf.extend_from_slice(&hop.tick_spacing.unwrap_or_default().to_be_bytes());
                    buf.extend_from_slice(hop.hooks.unwrap_or_default().into_word().as_slice());
                }
                HopVenue::V3 => {
                    buf.extend_from_slice(hop.v3_pool.unwrap_or_default().into_word().as_slice());
                }
            }
        }
        keccak256(&buf)
    }

    /// The anti-hardcode invariant, applied to the bytes that will actually
    /// be executed.
    ///
    /// For every V4 hop: rebuild the `PoolKey` the way
    /// `RadarSwapperV4._swapV4` will rebuild it from this hop's own
    /// `tokenIn`/`tokenOut`/`fee`/`tickSpacing`/`hooks`, and require it to
    /// hash to the `PoolId` observed in the leader's receipt. A hop that
    /// fails carries fields belonging to some other pool, which means the
    /// contract would swap against a pool nobody verified — always fatal,
    /// never a warning.
    ///
    /// V3 hops are verified by construction: the pool address in the hop is
    /// the same address the swap log was emitted by, and it is what the
    /// contract calls directly. There is no derivation to check, only its
    /// presence.
    pub fn verify(&self) -> Result<(), PlanRejection> {
        for hop in &self.hops {
            match hop.venue {
                HopVenue::V4 => {
                    let observed = hop.pool_id.ok_or(PlanRejection::PoolKeyUnverified)?;
                    let implied = hop
                        .implied_pool_key()
                        .ok_or(PlanRejection::PoolKeyUnverified)?;
                    if !implied.verify(observed) {
                        return Err(PlanRejection::PoolKeyUnverified);
                    }
                }
                HopVenue::V3 => {
                    if hop.v3_pool.is_none() {
                        return Err(PlanRejection::PoolKeyUnverified);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Why a receipt did not produce an executable plan.
///
/// These strings land in `leader_trades.route_plan_reason` and are queried
/// by operators to size the remaining V4 opportunity, so each one names a
/// distinct, actionable cause and none of them is a catch-all. Renaming one
/// breaks existing dashboards and saved queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanRejection {
    /// The receipt contained no swap event this codebase can decode.
    NoSwaps,
    /// A swap was found but its pool's currencies could not be resolved, so
    /// its direction is unknown. Usually a V4 pool whose `PoolKey` is not in
    /// the registry yet — retryable once the indexer warms.
    UnknownCurrencies,
    /// Swaps resolved, but none of them chains from a fundable input
    /// currency to the copied token.
    NoPathToToken,
    /// More than one distinct path reaches the token. A split route is not
    /// something `RadarSwapperV4` can express, and guessing which leg to
    /// copy would misprice the trade.
    AmbiguousPath,
    /// The path crosses a Uniswap V2 pair. No audited V2 leg exists in the
    /// swapper.
    UnsupportedVenue,
    /// The path is longer than [`MAX_HOPS`].
    HopLimit,
    /// Consecutive hops don't chain by exact token identity — the off-chain
    /// mirror of `RadarSwapperV4`'s `BrokenPath()` revert.
    BrokenPath,
    /// A path exists but starts from a currency the swapper holds no float
    /// of (anything other than native ETH or WETH).
    InputCurrencyUnsupported,
    /// A V4 hop's implied `PoolKey` does not reproduce the `PoolId` observed
    /// in the receipt. The anti-hardcode invariant failing is always a hard
    /// reject, never a warning.
    PoolKeyUnverified,
    /// A `PoolManager.Swap` log came from an address other than the
    /// configured `V4_POOL_MANAGER` — a topic0 collision at an unrelated
    /// contract, not proof of a V4 swap.
    WrongPoolManager,
    /// No `V4_POOL_MANAGER` is configured, so no V4 swap in this receipt can
    /// be attributed to anything. Distinct from [`WrongPoolManager`]: that
    /// one is a suspicious log, this one is missing configuration.
    ///
    /// [`WrongPoolManager`]: PlanRejection::WrongPoolManager
    PoolManagerUnconfigured,
}

impl PlanRejection {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoSwaps => "plan_no_swaps",
            Self::UnknownCurrencies => "plan_unknown_currencies",
            Self::NoPathToToken => "plan_no_path_to_token",
            Self::AmbiguousPath => "plan_ambiguous_path",
            Self::UnsupportedVenue => "plan_unsupported_venue",
            Self::HopLimit => "plan_hop_limit",
            Self::BrokenPath => "plan_broken_path",
            Self::InputCurrencyUnsupported => "plan_input_currency_unsupported",
            Self::PoolKeyUnverified => "plan_pool_key_unverified",
            Self::WrongPoolManager => "plan_wrong_pool_manager",
            Self::PoolManagerUnconfigured => "plan_pool_manager_unconfigured",
        }
    }
}

impl std::fmt::Display for PlanRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Schema version for `leader_trades.route_plan_json`. Bump on any
/// incompatible change to [`RoutePlanRecord`] or [`RoutePlan`]'s wire shape,
/// so a reader can tell an old row from a malformed one.
pub const ROUTE_PLAN_SCHEMA_VERSION: u32 = 1;

/// A [`RoutePlan`] plus the audit metadata required to persist it (spec
/// §4.1): which chain, which leader transaction, which block, and what the
/// static hook classification was at reconstruction time.
///
/// Deliberately a wrapper rather than extra fields on `RoutePlan`.
/// [`RoutePlan::plan_hash`] must identify the *path*, so that the reversed
/// buy plan hashes equal to the observed sell plan — a property this
/// codebase relies on to prove an exit routes back the way the entry came.
/// Folding a transaction hash into that identity would destroy it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePlanRecord {
    pub schema_version: u32,
    pub chain_id: u64,
    /// The leader transaction this plan was reconstructed from.
    pub leader_tx: B256,
    /// `None` for a receipt that arrived without a block number (pending).
    pub observed_block: Option<u64>,
    pub plan: RoutePlan,
    /// Denormalized [`RoutePlan::plan_hash`] so a stored row can be compared
    /// and grouped in SQL without deserializing and re-hashing every plan.
    pub plan_hash: B256,
    /// Static hook classification per hop, index-aligned with
    /// `plan.hops()`. `None` for a V3 hop, which has no hook.
    pub hook_risks: Vec<Option<String>>,
}

impl RoutePlanRecord {
    pub fn new(
        plan: RoutePlan,
        chain_id: u64,
        leader_tx: B256,
        observed_block: Option<u64>,
    ) -> Self {
        let plan_hash = plan.plan_hash();
        let hook_risks = plan
            .hops()
            .iter()
            .map(|hop| {
                hop.hooks.map(|h| {
                    hook_risk_label(crate::venues::classify_hook(&format!("{h:#x}"))).to_string()
                })
            })
            .collect();
        Self {
            schema_version: ROUTE_PLAN_SCHEMA_VERSION,
            chain_id,
            leader_tx,
            observed_block,
            plan,
            plan_hash,
            hook_risks,
        }
    }
}

/// Stable snake_case names for [`crate::venues::HookRisk`]. Written to a
/// database column, so these are an interface, not a debug rendering —
/// `{:?}` would silently change if the enum's variants were ever renamed.
fn hook_risk_label(risk: crate::venues::HookRisk) -> &'static str {
    match risk {
        crate::venues::HookRisk::None => "none",
        crate::venues::HookRisk::CannotRewriteAmounts => "cannot_rewrite_amounts",
        crate::venues::HookRisk::CanRewriteAmounts => "can_rewrite_amounts",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 2026-07-26 reference pool: CARCAT/native ETH on Robinhood Chain,
    /// `PoolId 0x2c343fdc…cb03`, verified live in Phase 0.
    const CARCAT: &str = "0xf12d7850fdfacb3aef433b96a76774a62353cccc";
    const REFERENCE_POOL_ID: &str =
        "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03";
    const HOOK: &str = "0x31200554eca1eff6d130dbec7975afa1234b60cc";

    fn carcat() -> Address {
        CARCAT.parse().unwrap()
    }

    fn addr(byte: u8) -> Address {
        let mut bytes = [0u8; 20];
        bytes[19] = byte;
        Address::from(bytes)
    }

    fn reference_key() -> PoolKey {
        PoolKey {
            currency0: "0x0000000000000000000000000000000000000000".to_string(),
            currency1: CARCAT.to_string(),
            fee: 0,
            tick_spacing: 200,
            hooks: HOOK.to_string(),
        }
    }

    fn reference_pool_id() -> B256 {
        REFERENCE_POOL_ID.parse().unwrap()
    }

    fn buy_hop() -> PlanHop {
        PlanHop::v4(NATIVE, carcat(), &reference_key(), reference_pool_id())
            .expect("reference key should build a V4 hop")
    }

    /// The single most important property in this module: a hop rebuilds the
    /// `PoolKey` the way `RadarSwapperV4._swapV4` does on-chain — sorting
    /// `tokenIn`/`tokenOut` by raw address value — and that rebuilt key must
    /// reproduce the `PoolId` actually observed in the leader's receipt. If
    /// these two derivations ever diverge, the contract would swap against a
    /// different pool than the one we verified.
    #[test]
    fn implied_pool_key_reproduces_the_observed_pool_id() {
        let hop = buy_hop();
        let implied = hop.implied_pool_key().expect("a V4 hop implies a key");
        assert_eq!(implied, reference_key());
        assert_eq!(implied.derive_pool_id(), Some(reference_pool_id()));
    }

    /// Direction must not change the implied key: the sell leg trades the
    /// same pool, so sorting has to produce the identical currency ordering.
    #[test]
    fn implied_pool_key_is_direction_independent() {
        let buy = buy_hop();
        let sell = buy.reversed();
        assert_eq!(sell.token_in, carcat());
        assert_eq!(sell.token_out, NATIVE);
        assert_eq!(sell.implied_pool_key(), buy.implied_pool_key());
    }

    #[test]
    fn reversed_plan_flips_endpoints_and_hop_order() {
        let weth: Address = "0x4200000000000000000000000000000000000006"
            .parse()
            .unwrap();
        let mid: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let v3_pool: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let plan = RoutePlan::new(vec![
            PlanHop::v3(weth, mid, v3_pool),
            PlanHop::v4(mid, carcat(), &reference_key(), reference_pool_id()).unwrap(),
        ])
        .expect("a contiguous two-hop path is valid");

        assert_eq!(plan.input_currency(), weth);
        assert_eq!(plan.output_token(), carcat());

        let back = plan.reversed();
        assert_eq!(back.input_currency(), carcat());
        assert_eq!(back.output_token(), weth);
        assert_eq!(back.hops()[0].venue, HopVenue::V4);
        assert_eq!(back.hops()[1].venue, HopVenue::V3);
    }

    /// Mirrors `RadarSwapperV4.unlockCallback`'s `BrokenPath()` revert. Native
    /// ETH and WETH are distinct tokens to that check, so a V3 hop paying out
    /// WETH cannot feed a V4 hop that expects native — there is no implicit
    /// unwrap on-chain and there must be none here.
    #[test]
    fn new_rejects_a_path_whose_hops_do_not_chain() {
        let weth: Address = "0x4200000000000000000000000000000000000006"
            .parse()
            .unwrap();
        let v3_pool: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let err = RoutePlan::new(vec![
            PlanHop::v3(carcat(), weth, v3_pool),
            buy_hop(), // expects NATIVE in, but the previous hop paid out WETH
        ])
        .expect_err("WETH out then native in is a broken path");
        assert_eq!(err, PlanRejection::BrokenPath);
        assert_eq!(err.as_str(), "plan_broken_path");
    }

    #[test]
    fn new_rejects_an_empty_path() {
        assert_eq!(RoutePlan::new(vec![]).unwrap_err(), PlanRejection::NoSwaps);
    }

    #[test]
    fn new_rejects_a_path_longer_than_max_hops() {
        let pool = addr(0xEE);
        let mut hops = Vec::new();
        let mut prev = NATIVE;
        for i in 1..=(MAX_HOPS + 1) as u8 {
            let next = addr(i);
            hops.push(PlanHop::v3(prev, next, pool));
            prev = next;
        }
        assert_eq!(RoutePlan::new(hops).unwrap_err(), PlanRejection::HopLimit);
    }

    /// The hash is an identity for "this exact path, in this exact
    /// direction". Later plans use it for idempotency and to detect that the
    /// route drifted between the decision and the broadcast, so buy and sell
    /// legs of the same pool must not collide.
    #[test]
    fn plan_hash_distinguishes_direction_and_pool() {
        let plan = RoutePlan::new(vec![buy_hop()]).unwrap();
        assert_ne!(plan.plan_hash(), plan.reversed().plan_hash());

        let mut other_key = reference_key();
        other_key.fee = 3_000;
        let other = RoutePlan::new(vec![PlanHop::v4(
            NATIVE,
            carcat(),
            &other_key,
            reference_pool_id(),
        )
        .unwrap()])
        .unwrap();
        assert_ne!(plan.plan_hash(), other.plan_hash());
    }

    #[test]
    fn plan_hash_is_stable_across_equal_plans() {
        let a = RoutePlan::new(vec![buy_hop()]).unwrap();
        let b = RoutePlan::new(vec![buy_hop()]).unwrap();
        assert_eq!(a.plan_hash(), b.plan_hash());
    }

    #[test]
    fn every_rejection_has_a_distinct_stable_string() {
        use PlanRejection::*;
        let all = [
            NoSwaps,
            UnknownCurrencies,
            NoPathToToken,
            AmbiguousPath,
            UnsupportedVenue,
            HopLimit,
            BrokenPath,
            InputCurrencyUnsupported,
            PoolKeyUnverified,
            WrongPoolManager,
            PoolManagerUnconfigured,
        ];
        let mut seen = std::collections::HashSet::new();
        for reason in all {
            assert!(reason.as_str().starts_with("plan_"), "{reason:?}");
            assert!(
                seen.insert(reason.as_str()),
                "duplicate string for {reason:?}"
            );
        }
    }

    #[test]
    fn verify_accepts_a_hop_whose_implied_key_matches_the_observed_pool_id() {
        let plan = RoutePlan::new(vec![buy_hop()]).unwrap();
        assert_eq!(plan.verify(), Ok(()));
    }

    /// The attack this exists to stop: a hop that names a real pool's
    /// `PoolId` but carries fee/tickSpacing/hooks belonging to a different
    /// pool. The contract would rebuild the key from those fields and swap
    /// somewhere we never verified, so the mismatch has to be fatal here.
    #[test]
    fn verify_rejects_a_hop_whose_fields_do_not_reproduce_the_pool_id() {
        let mut hop = buy_hop();
        hop.fee = Some(3_000); // the real pool's fee is 0
        let plan = RoutePlan::new(vec![hop]).unwrap();
        assert_eq!(plan.verify(), Err(PlanRejection::PoolKeyUnverified));
    }

    #[test]
    fn verify_rejects_a_hop_whose_hook_was_swapped_out() {
        let mut hop = buy_hop();
        hop.hooks = Some(Address::ZERO);
        let plan = RoutePlan::new(vec![hop]).unwrap();
        assert_eq!(plan.verify(), Err(PlanRejection::PoolKeyUnverified));
    }

    #[test]
    fn verify_rejects_a_v4_hop_with_no_observed_pool_id() {
        let mut hop = buy_hop();
        hop.pool_id = None;
        let plan = RoutePlan::new(vec![hop]).unwrap();
        assert_eq!(plan.verify(), Err(PlanRejection::PoolKeyUnverified));
    }

    /// V3 hops carry a pool address, which is its own identity — there is no
    /// key to re-derive, so they must pass without inventing a check.
    #[test]
    fn verify_accepts_v3_hops() {
        let weth: Address = "0x4200000000000000000000000000000000000006"
            .parse()
            .unwrap();
        let v3_pool: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let plan = RoutePlan::new(vec![PlanHop::v3(weth, carcat(), v3_pool)]).unwrap();
        assert_eq!(plan.verify(), Ok(()));
    }

    #[test]
    fn verify_rejects_a_v3_hop_with_no_pool_address() {
        let weth: Address = "0x4200000000000000000000000000000000000006"
            .parse()
            .unwrap();
        let v3_pool: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let mut hop = PlanHop::v3(weth, carcat(), v3_pool);
        hop.v3_pool = None;
        let plan = RoutePlan::new(vec![hop]).unwrap();
        assert_eq!(plan.verify(), Err(PlanRejection::PoolKeyUnverified));
    }

    /// Verification must hold after reversal too, or the sell leg could be
    /// routed somewhere the buy leg never was.
    #[test]
    fn verify_holds_for_the_reversed_plan() {
        let plan = RoutePlan::new(vec![buy_hop()]).unwrap();
        assert_eq!(plan.reversed().verify(), Ok(()));
    }

    /// The plan is persisted as JSONB and read back by operators and by
    /// later plans' reconciliation. A round trip that loses a hop's hook or
    /// tick spacing would silently change which pool the plan names.
    #[test]
    fn plan_survives_a_json_round_trip_unchanged() {
        let weth: Address = "0x4200000000000000000000000000000000000006"
            .parse()
            .unwrap();
        let mid: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let v3_pool: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let plan = RoutePlan::new(vec![
            PlanHop::v3(weth, mid, v3_pool),
            PlanHop::v4(mid, carcat(), &reference_key(), reference_pool_id()).unwrap(),
        ])
        .unwrap();

        let json = serde_json::to_value(&plan).expect("plan should serialize");
        let back: RoutePlan = serde_json::from_value(json).expect("plan should deserialize");
        assert_eq!(back, plan);
        assert_eq!(back.plan_hash(), plan.plan_hash());
    }

    #[test]
    fn record_carries_the_audit_metadata_the_plan_deliberately_omits() {
        let plan = RoutePlan::new(vec![buy_hop()]).unwrap();
        let tx = B256::from([9u8; 32]);
        let record = RoutePlanRecord::new(plan.clone(), 4663, tx, Some(19_959_448));

        assert_eq!(record.schema_version, ROUTE_PLAN_SCHEMA_VERSION);
        assert_eq!(record.chain_id, 4663);
        assert_eq!(record.leader_tx, tx);
        assert_eq!(record.observed_block, Some(19_959_448));
        assert_eq!(record.plan_hash, plan.plan_hash());
    }

    /// The reference pool's hook holds both `*_RETURNS_DELTA` flags, so it can
    /// rewrite swap amounts. Recording that per hop is what lets an operator
    /// tell a route that merely *has* a hook from one that can tax it.
    #[test]
    fn record_classifies_each_v4_hops_hook() {
        let v3_pool: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let weth: Address = "0x4200000000000000000000000000000000000006"
            .parse()
            .unwrap();
        let plan = RoutePlan::new(vec![PlanHop::v3(weth, NATIVE, v3_pool), buy_hop()]).unwrap();
        let record = RoutePlanRecord::new(plan, 4663, B256::ZERO, None);
        assert_eq!(
            record.hook_risks,
            vec![None, Some("can_rewrite_amounts".to_string())],
            "index-aligned with hops; V3 hops have no hook to classify"
        );
    }

    /// The whole envelope has to survive Postgres, not just the inner plan.
    #[test]
    fn record_survives_a_json_round_trip_unchanged() {
        let plan = RoutePlan::new(vec![buy_hop()]).unwrap();
        let record = RoutePlanRecord::new(plan, 4663, B256::from([9u8; 32]), Some(1));
        let json = serde_json::to_value(&record).expect("record should serialize");
        let back: RoutePlanRecord =
            serde_json::from_value(json).expect("record should deserialize");
        assert_eq!(back, record);
    }
}
