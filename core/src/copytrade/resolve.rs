//! `resolve_route` — Seam 3 of the plan, made venue-agnostic (2026-07-24).
//! Turns a bare token address (plus the receipt the watcher already fetched
//! for classification) into either an executable `TokenLaunch` — everything
//! the unchanged V3 execution body (manager/executor/paper/store) needs —
//! or a durably-recorded `Observed` route for a venue with no execution
//! adapter yet, so the trade is visible/alertable instead of silently
//! dropped. See the `venues` module doc comment for the resolver tier order
//! and its rationale.

use crate::chain;
use crate::detector;
use crate::store::Store;
use crate::types::TokenLaunch;
use crate::venues::{
    extract_amm_route_from_receipt, v4_swap_candidates, PoolKey, ResolveSource, RouteCache,
    RouteConfidence, RouteDescriptor, V4SwapCandidate, VenueKind,
};
use alloy::primitives::{Address, B256};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol;
use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

sol! {
    #[sol(rpc)]
    contract IUniswapV3Factory {
        function getPool(address tokenA, address tokenB, uint24 fee) external view returns (address pool);
    }
}

/// Uniswap V3's standard fee tiers, most-common-first for this chain's
/// memecoin pools (favors fewer RPC round trips for the typical case —
/// `detector`'s own PoolCreated decode has observed 10000 far more than the
/// others). Only consulted by the Tier-3 factory-scan fallback now — the
/// receipt-derived path (Tier 2) needs no fee tier guess at all.
const FEE_TIERS: [u32; 4] = [10_000, 3_000, 500, 100];

/// Persist a resolved symbol onto `launches` when the column is still empty.
async fn ensure_persisted_token_symbol(
    rpc: &str,
    store: &Store,
    token: &str,
    token_addr: Address,
    gmgn_api_key: Option<&str>,
) -> Result<()> {
    if store.get_token_symbol(token).await?.is_some() {
        return Ok(());
    }
    if let Some(symbol) = chain::resolve_token_symbol(rpc, token_addr, gmgn_api_key).await? {
        store.set_token_symbol(token, &symbol).await?;
    }
    Ok(())
}

/// What `resolve_route` learned about a token's route.
#[derive(Debug, Clone)]
pub enum ResolveOutcome {
    /// A route with a working V3 execution adapter — proceed to `copy_enter`
    /// using `launch` exactly as before this module existed.
    Executable(TokenLaunch, RouteDescriptor),
    /// A route was identified but is not yet an `Executable` launch shape.
    /// V4 stays here on purpose: live authorization also requires the cold
    /// simulator + a verified `RoutePlanRecord` in the watcher (Task 9), not
    /// a pool-only `TokenLaunch`. V2/unknown remain observed-only.
    Observed(RouteDescriptor),
    /// No recognizable route at all — the historical "no resolvable WETH
    /// pool" case.
    NotFound,
}

fn route_to_launch(token: &str, route: &RouteDescriptor) -> Option<TokenLaunch> {
    // V4 is intentionally not promoted here — see `ResolveOutcome::Observed`.
    if route.venue != VenueKind::V3 {
        return None;
    }
    Some(TokenLaunch {
        token_address: token.to_string(),
        pool_address: route.pool_address.clone()?,
        weth_is_token0: route.weth_is_token0?,
        // Never read by any pricing/simulation/execution path (see the
        // plan's implementation notes) — purely informational metadata, so
        // a receipt-derived route's placeholder `0` here is not a
        // functional gap.
        fee_tier: route.fee_tier.unwrap_or(0),
        deployer: None,
        launch_block: 0,
    })
}

fn outcome_for_route(token: &str, route: RouteDescriptor) -> ResolveOutcome {
    match route_to_launch(token, &route) {
        Some(launch) => ResolveOutcome::Executable(launch, route),
        None => ResolveOutcome::Observed(route),
    }
}

/// Resolve (and durably persist) the route for `token`, WETH-quoted,
/// preferring cheaper/warmer sources first — see the `venues` module doc
/// comment for the full tier list and its "no N-factory hot-path scan"
/// acceptance criterion. `receipt` is the transaction the watcher already
/// fetched to classify this trade, `leader`/`weth`/`is_buy` are needed to
/// pick the right Transfer leg during receipt extraction (Tier 2).
///
/// `pool_manager` is the configured `V4_POOL_MANAGER` address (2026-07-26
/// plan §3/Phase 0), if set — passed straight through to
/// `extract_route_from_receipt` so a V4 route whose `Swap` log was actually
/// emitted by that address gets `RouteConfidence::Verified` instead of the
/// historical hardcoded `Observed`.
///
/// Fails CLOSED: `Ok(ResolveOutcome::NotFound)` (never an `Err` for "no
/// pool found"), so one bad/no-pool token just gets skipped/recorded by the
/// caller rather than crashing the watcher.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_route(
    rpc: &str,
    factories: &[Address],
    store: &Store,
    cache: &RouteCache,
    token: &str,
    leader: Address,
    weth: Address,
    receipt: &TransactionReceipt,
    is_buy: bool,
    allow_factory_scan_fallback: bool,
    pool_manager: Option<Address>,
    gmgn_api_key: Option<&str>,
) -> Result<ResolveOutcome> {
    let token = token.to_ascii_lowercase();
    let token_addr: Address = token
        .parse()
        .map_err(|_| anyhow!("unparseable token address '{token}'"))?;

    // Tier 0: process-local warm cache — zero RPCs, zero DB round trips,
    // except for a V4 route still missing its `PoolKey` (see
    // `ensure_v4_pool_key`), which costs one indexed read to give the indexer
    // a chance to have warmed it since. `None` from `ensure_v4_pool_key` means
    // the cached route was proven wrong and dropped, so fall through and
    // re-derive it from the receipt this trade already carries.
    if let Some(route) = cache.get(&token) {
        if let Some(route) =
            ensure_v4_pool_key(rpc, store, cache, &token, token_addr, pool_manager, route).await
        {
            return Ok(outcome_for_route(&token, route));
        }
    }

    // Tier 1a: `launches` (unchanged V3-only table, still the execution
    // source of truth for the one venue that can execute).
    if let Some(launch) = store.get_launch(&token).await? {
        // Cosmetic backfill: tokens resolved before symbol wiring (or whose
        // earlier `symbol()` call failed) stay blank forever otherwise.
        if let Err(e) =
            ensure_persisted_token_symbol(rpc, store, &token, token_addr, gmgn_api_key).await
        {
            tracing::debug!(%token, ?e, "token_symbol backfill failed (non-fatal)");
        }
        let route = RouteDescriptor::v3(
            launch.pool_address.clone(),
            launch.weth_is_token0,
            launch.fee_tier,
            ResolveSource::Registry,
            RouteConfidence::Verified,
        );
        cache.put(token.clone(), route.clone());
        return Ok(ResolveOutcome::Executable(launch, route));
    }
    // Tier 1b: the venue-agnostic registry (V2/V4/unknown routes recorded
    // by a prior sighting of this same token).
    if let Some(route) = store.get_venue_registry(&token).await? {
        if let Some(route) =
            ensure_v4_pool_key(rpc, store, cache, &token, token_addr, pool_manager, route).await
        {
            cache.put(token.clone(), route.clone());
            return Ok(outcome_for_route(&token, route));
        }
    }

    // Tier 2: receipt-derived extraction. This is the hot path for a
    // never-before-seen token — the receipt is already in hand (fetched
    // for classification), so this adds no discovery RPC at all beyond, at
    // most, one `totalSupply()` read for the MC filter (same as before).
    //
    // V4 is attempted first but, unlike every other venue here, cannot be
    // decided from the receipt alone (see `venues::extract::v4_swap_candidates`).
    // It either yields a pool that provably trades `token_addr`, or it declines
    // and the V2/V3 counterparty path runs — which is what stops a V4 swap for
    // an unrelated token from masking this token's own executable V3 pool.
    let receipt_route = match select_v4_route(rpc, store, pool_manager, receipt, token_addr).await {
        Some(route) => Some(route),
        None => extract_amm_route_from_receipt(receipt, leader, token_addr, is_buy),
    };
    if let Some(route) = receipt_route {
        if route.venue == VenueKind::V3 {
            if let Some(launch) = route_to_launch(&token, &route) {
                store.insert_launch(&launch).await?;
                match chain::token_total_supply(rpc, token_addr).await {
                    Ok(supply) if supply > 0.0 => {
                        if let Err(e) = store.set_total_supply(&token, supply).await {
                            tracing::warn!(%token, ?e, "failed to persist total_supply for receipt-resolved launch (non-fatal)");
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::debug!(%token, ?e, "total_supply read failed for receipt-resolved launch")
                    }
                }
                match ensure_persisted_token_symbol(rpc, store, &token, token_addr, gmgn_api_key)
                    .await
                {
                    Ok(()) => {}
                    Err(e) => {
                        tracing::debug!(%token, ?e, "token_symbol persist failed (non-fatal)")
                    }
                }
                if let Err(e) = store.upsert_venue_registry(&token, &route).await {
                    tracing::warn!(%token, ?e, "failed to persist venue_registry row (non-fatal)");
                }
                cache.put(token.clone(), route.clone());
                return Ok(ResolveOutcome::Executable(launch, route));
            }
        }
        if let Err(e) = store.upsert_venue_registry(&token, &route).await {
            tracing::warn!(%token, ?e, "failed to persist venue_registry row (non-fatal)");
        }
        cache.put(token.clone(), route.clone());
        return Ok(ResolveOutcome::Observed(route));
    }

    // Tier 3 (disabled-by-default-eligible diagnostic fallback — see
    // `Config::copy_allow_factory_scan_fallback`): brute-force `getPool`
    // scan across every configured V3 factory/fee-tier combination. Kept
    // as a safety net for the (should be rare, once Tier 2 covers the
    // common case) situation where a V3 Swap log didn't directly touch the
    // target token's own pool.
    if allow_factory_scan_fallback {
        for &factory in factories {
            if let Some(launch) =
                factory_scan_v3(rpc, factory, store, &token, token_addr, weth, gmgn_api_key).await?
            {
                let route = RouteDescriptor::v3(
                    launch.pool_address.clone(),
                    launch.weth_is_token0,
                    launch.fee_tier,
                    ResolveSource::FactoryScan,
                    RouteConfidence::Verified,
                );
                if let Err(e) = store.upsert_venue_registry(&token, &route).await {
                    tracing::warn!(%token, ?e, "failed to persist venue_registry row (non-fatal)");
                }
                cache.put(token.clone(), route.clone());
                return Ok(ResolveOutcome::Executable(launch, route));
            }
        }
    }

    tracing::debug!(%token, "resolve_route: no route found via cache, registry, receipt, or factory scan");
    Ok(ResolveOutcome::NotFound)
}

/// Pick the V4 pool in `receipt` that actually trades `token`, if any.
///
/// A `PoolManager.Swap` log carries only a `PoolId`, so "which pool did the
/// copied token trade on" is not answerable from the receipt — it needs each
/// candidate's `PoolKey`. This function is where that lookup happens, and it
/// exists because the previous code skipped the question entirely: it took the
/// first V4 swap in the receipt and assumed it belonged to the token being
/// copied. For a multi-hop leader trade that assumption is simply false, and it
/// put paper position #789 on a pool sharing no currency with its own token
/// (`docs/BUGS.md` #10).
///
/// Returns `None` when the token demonstrably did not trade on V4 here, so the
/// caller falls through to the V2/V3 extractor. That fall-through matters on
/// its own: a leader tx can swap one token on V4 and another on V3, and the old
/// short-circuit misfiled the V3 one — an *executable* route — as observed-only.
///
/// Cost discipline: every candidate is checked against the `v4_pools` registry
/// first (one indexed read each, no RPC). The genesis-scanning `Initialize`
/// fallback is reserved for single-hop receipts, where the pool can still
/// become executable; spending ~1.7s per pool to pin down which hop of a
/// multi-hop route we're looking at buys nothing, since the hop count alone
/// already rules the route out.
async fn select_v4_route(
    rpc: &str,
    store: &Store,
    pool_manager: Option<Address>,
    receipt: &alloy::rpc::types::TransactionReceipt,
    token: Address,
) -> Option<RouteDescriptor> {
    let candidates = v4_swap_candidates(receipt);
    if candidates.is_empty() {
        return None;
    }
    let hops = candidates.len();
    // Only logs emitted by the *configured* PoolManager prove the topic0 match
    // wasn't a collision at an unrelated contract (2026-07-26 plan §2.8/Phase
    // 0). If any candidate came from somewhere else, don't promote the lot.
    let confidence =
        if pool_manager.is_some() && candidates.iter().all(|c| pool_manager == Some(c.emitter)) {
            RouteConfidence::Verified
        } else {
            RouteConfidence::Observed
        };
    let describe = |pool_id: Option<String>, key: Option<PoolKey>| {
        let route = RouteDescriptor::v4(pool_id, ResolveSource::Receipt, confidence)
            .with_v4_pool_count(hops);
        match key {
            Some(key) => route.with_verified_pool_key(key),
            None => route,
        }
    };

    let mut unresolved: Vec<&V4SwapCandidate> = Vec::new();
    for candidate in &candidates {
        let pool_id_str = format!("{:#x}", candidate.pool_id);
        match pool_key_from_registry(store, &pool_id_str, candidate.pool_id).await {
            Some(key) if key.contains(token) => {
                return Some(describe(Some(pool_id_str), Some(key)))
            }
            Some(_) => {}
            None => unresolved.push(candidate),
        }
    }

    // Every candidate's key was known and none of them trades this token —
    // positive proof the token's leg was not V4. Let the V2/V3 extractor have it.
    if unresolved.is_empty() {
        tracing::debug!(
            %token, hops,
            "receipt has V4 swaps but none on this token's pool; deferring to the V2/V3 extractor"
        );
        return None;
    }

    // With no configured `PoolManager` there is nothing left to verify against
    // — not the emitters, not the remaining keys, not the settlement. Record
    // the venue anyway, preserving the visibility this path had before pool
    // selection existed: a route with no `pool_key` cannot be simulated or
    // held, so the gate simply reports why it's unusable.
    let Some(pool_manager) = pool_manager else {
        let pool_id = (hops == 1).then(|| format!("{:#x}", candidates[0].pool_id));
        return Some(describe(pool_id, None));
    };

    if hops == 1 {
        let candidate = unresolved[0];
        let pool_id_str = format!("{:#x}", candidate.pool_id);
        if let Some(key) = pool_key_from_chain(
            rpc,
            store,
            Some(pool_manager),
            &pool_id_str,
            candidate.pool_id,
        )
        .await
        {
            return if key.contains(token) {
                Some(describe(Some(pool_id_str), Some(key)))
            } else {
                tracing::debug!(%token, pool_id = %pool_id_str, "the receipt's only V4 pool does not trade this token; deferring to the V2/V3 extractor");
                None
            };
        }
        // Key unresolvable, but with a single V4 pool in the receipt there is
        // no ambiguity about *which* pool it would be — so if the token really
        // settled against the PoolManager, record the pool and let
        // `ensure_v4_pool_key` retry the key on a later sighting.
        return crate::venues::extract::token_settled_against_pool_manager(
            receipt,
            token,
            pool_manager,
        )
        .then(|| describe(Some(pool_id_str), None));
    }

    // Multi-hop with at least one unknown key. Which pool holds the token is
    // still unknown, and deliberately left that way rather than guessed at —
    // the hop count alone is enough to classify the route, and attaching no
    // `pool_id`/`pool_key` keeps every downstream sim and paper-position path
    // from acting on a pool nobody verified.
    if !crate::venues::extract::token_settled_against_pool_manager(receipt, token, pool_manager) {
        return None;
    }
    tracing::info!(%token, hops, "multi-hop V4 route; recording without a specific pool");
    Some(describe(None, None))
}

/// `v4_pools` registry lookup, with the mandatory `PoolId` re-verification —
/// one indexed primary-key read, no RPC, no attempt budget. This is also how a
/// pool the `Initialize` indexer warmed *after* a token's first sighting gets
/// picked up.
async fn pool_key_from_registry(
    store: &Store,
    pool_id_str: &str,
    pool_id: B256,
) -> Option<PoolKey> {
    match store.get_v4_pool(pool_id_str).await {
        Ok(Some(key)) if key.verify(pool_id) => Some(key),
        Ok(Some(_)) => {
            tracing::warn!(pool_id = %pool_id_str, "v4_pools row failed PoolId verification; ignoring it");
            None
        }
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(pool_id = %pool_id_str, ?e, "v4_pools lookup failed");
            None
        }
    }
}

/// On-demand `Initialize` log lookup, persisted to `v4_pools` on success.
/// Bounded by [`MAX_POOL_KEY_FETCH_ATTEMPTS`] — this scans from genesis.
async fn pool_key_from_chain(
    rpc: &str,
    store: &Store,
    pool_manager: Option<Address>,
    pool_id_str: &str,
    pool_id: B256,
) -> Option<PoolKey> {
    let pool_manager = pool_manager?;
    if !claim_pool_key_attempt(pool_id_str) {
        return None;
    }
    match crate::venues::pool_key::fetch_pool_key(rpc, pool_manager, pool_id).await {
        Ok(Some((key, block_number))) => {
            if let Err(e) = store.upsert_v4_pool(pool_id_str, &key, block_number).await {
                tracing::warn!(pool_id = %pool_id_str, ?e, "failed to persist resolved v4 PoolKey (non-fatal)");
            }
            Some(key)
        }
        // A pool whose `Initialize` genuinely isn't findable. Logged at `warn`
        // rather than `debug` (2026-07-27): this was silent for the entire
        // window in which the fallback's filter was broken and never resolved
        // anything, which is precisely why it went unnoticed.
        Ok(None) => {
            tracing::warn!(pool_id = %pool_id_str, "no verifiable v4 Initialize log found for pool");
            None
        }
        Err(e) => {
            tracing::warn!(pool_id = %pool_id_str, ?e, "v4 Initialize log lookup failed");
            None
        }
    }
}

/// Attach a verified `PoolKey` to a V4 `route` (plan §4.1 resolution order,
/// tiers 2-3): the durable `v4_pools` registry first, then a live `Initialize`
/// log lookup if `pool_manager` is configured. Returns `route` unchanged (still
/// `Observed`/no `pool_key`) if neither source has it — never blocks or fails
/// the caller; a route without a resolved `PoolKey` is simply not tradable yet,
/// which is already `resolve::ResolveOutcome`'s contract for V4 (`Observed`,
/// not `Executable`).
///
/// A key that resolves but does *not* trade this route's token means the route
/// itself is wrong, not merely incomplete — a stored `pool_id` is only as
/// trustworthy as the pass that wrote it, and rows written before the
/// `docs/BUGS.md` #10 fix can name an unrelated pool.
async fn resolve_v4_pool_key(
    rpc: &str,
    store: &Store,
    pool_manager: Option<Address>,
    token: Address,
    route: RouteDescriptor,
) -> V4KeyResolution {
    let Some(pool_id_str) = route.pool_id.clone() else {
        return V4KeyResolution::Unresolved(route);
    };
    let Ok(pool_id) = pool_id_str.parse::<B256>() else {
        return V4KeyResolution::Unresolved(route);
    };

    let key = match pool_key_from_registry(store, &pool_id_str, pool_id).await {
        Some(key) => Some(key),
        None => pool_key_from_chain(rpc, store, pool_manager, &pool_id_str, pool_id).await,
    };
    match key {
        Some(key) if key.contains(token) => {
            V4KeyResolution::Attached(route.with_verified_pool_key(key))
        }
        Some(key) => {
            tracing::warn!(
                %token, pool_id = %pool_id_str, currency0 = %key.currency0, currency1 = %key.currency1,
                "stored v4 route names a pool that does not trade this token; discarding the route"
            );
            V4KeyResolution::WrongPool
        }
        None => V4KeyResolution::Unresolved(route),
    }
}

/// What one `PoolKey` resolution attempt established about a V4 route. The
/// third variant is the one that matters: "no key yet" and "this route points
/// at the wrong pool" call for opposite responses — retry the first, delete the
/// second — and a bare `Option<PoolKey>` cannot tell them apart.
enum V4KeyResolution {
    /// A verified key for a pool that does trade the route's token.
    Attached(RouteDescriptor),
    /// No key yet, nothing ruled out — worth retrying on a later sighting.
    Unresolved(RouteDescriptor),
    /// The route's `pool_id` names a pool that provably does not trade this
    /// token. The route is wrong and every persisted copy should be dropped.
    WrongPool,
}

/// On-demand `Initialize` lookups allowed per pool, per process.
///
/// The lookup scans from genesis (see `pool_key::fetch_pool_key`), so it is
/// ~1.7s and must not be re-attempted on every sighting of a pool whose key
/// is genuinely unfindable. It is bounded rather than one-shot because the
/// common failure is transient (RPC hiccup), and process-local rather than
/// persisted because a restart is exactly when retrying is worthwhile.
const MAX_POOL_KEY_FETCH_ATTEMPTS: u8 = 3;

fn pool_key_attempts() -> &'static Mutex<HashMap<String, u8>> {
    static ATTEMPTS: OnceLock<Mutex<HashMap<String, u8>>> = OnceLock::new();
    ATTEMPTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether an on-demand fetch for `pool_id` is still within budget, counting
/// this call against it.
fn claim_pool_key_attempt(pool_id: &str) -> bool {
    let mut attempts = match pool_key_attempts().lock() {
        Ok(guard) => guard,
        // A poisoned mutex here only guards a retry counter; recovering is
        // strictly better than propagating a panic into the watcher.
        Err(poisoned) => poisoned.into_inner(),
    };
    let spent = attempts.entry(pool_id.to_string()).or_insert(0);
    if *spent >= MAX_POOL_KEY_FETCH_ATTEMPTS {
        return false;
    }
    *spent += 1;
    true
}

/// Re-attempt `PoolKey` resolution for a V4 route that reached us without
/// one, and durably record it if that succeeds.
///
/// Without this, a V4 route persisted key-less on its first sighting was
/// permanently stuck: `resolve_v4_pool_key` ran only in Tier 2, but Tier 0
/// (in-process cache) and Tier 1b (`venue_registry`) both return before Tier 2
/// is reached, so every later trade on that token — scale-ins and the eventual
/// sell — replayed the same key-less route with no path back to resolution,
/// even once the indexer had warmed the key. Measured 2026-07-27: 20 of 22 V4
/// tokens in production were in exactly this state.
///
/// Returns `None` when the stored route was proven to name the wrong pool: the
/// cached and persisted copies are dropped and the caller should fall through
/// to receipt extraction, which re-derives the route correctly from the trade
/// already in hand. Self-healing on this same trade rather than the next one.
async fn ensure_v4_pool_key(
    rpc: &str,
    store: &Store,
    cache: &RouteCache,
    token: &str,
    token_addr: Address,
    pool_manager: Option<Address>,
    route: RouteDescriptor,
) -> Option<RouteDescriptor> {
    if route.venue != VenueKind::V4 || route.pool_key.is_some() {
        return Some(route);
    }
    match resolve_v4_pool_key(rpc, store, pool_manager, token_addr, route).await {
        V4KeyResolution::Attached(resolved) => {
            if let Err(e) = store.upsert_venue_registry(token, &resolved).await {
                tracing::warn!(%token, ?e, "failed to persist re-resolved v4 route (non-fatal)");
            }
            cache.put(token.to_string(), resolved.clone());
            tracing::info!(%token, pool_id = ?resolved.pool_id, "re-resolved a previously key-less v4 route");
            Some(resolved)
        }
        V4KeyResolution::Unresolved(route) => Some(route),
        V4KeyResolution::WrongPool => {
            cache.invalidate(token);
            if let Err(e) = store
                .delete_venue_registry(token, VenueKind::V4.as_str())
                .await
            {
                tracing::warn!(%token, ?e, "failed to drop a v4 route that names the wrong pool (non-fatal)");
            }
            tracing::warn!(%token, "dropped a poisoned v4 route; re-deriving from this trade's receipt");
            None
        }
    }
}

/// Legacy brute-force scan: try `getPool(token, WETH, fee)` across the
/// standard fee tiers on one factory. Only reached from `resolve_route`'s
/// Tier 3 fallback now (see its doc comment) — no longer the primary path.
async fn factory_scan_v3(
    rpc: &str,
    factory: Address,
    store: &Store,
    token: &str,
    token_addr: Address,
    weth_addr: Address,
    gmgn_api_key: Option<&str>,
) -> Result<Option<TokenLaunch>> {
    let provider = crate::chain::http_provider(rpc)?;
    let f = IUniswapV3Factory::new(factory, &provider);

    for fee in FEE_TIERS {
        let fee_u24 = alloy::primitives::Uint::<24, 1>::from(fee);
        let pool = match f.getPool(token_addr, weth_addr, fee_u24).call().await {
            Ok(p) => p.pool,
            Err(e) => {
                tracing::debug!(%token, fee, ?e, "getPool call failed; trying next fee tier");
                continue;
            }
        };
        if pool == Address::ZERO {
            continue;
        }
        // Uniswap V3 always orders token0 < token1 by raw address value —
        // no extra `token0()` RPC round trip needed to determine ordering.
        let weth_is_token0 = weth_addr < token_addr;
        let launch = TokenLaunch {
            token_address: token.to_string(),
            pool_address: format!("{pool:#x}").to_ascii_lowercase(),
            weth_is_token0,
            fee_tier: fee,
            deployer: None,
            // Sentinel distinguishing a copytrade-synthesized row (never a
            // real block number) from a genuine PoolCreated detection.
            launch_block: 0,
        };
        store.insert_launch(&launch).await?;
        match chain::token_total_supply(rpc, token_addr).await {
            Ok(supply) => {
                if let Err(e) = store.set_total_supply(token, supply).await {
                    tracing::warn!(%token, ?e, "failed to persist total_supply for resolved launch (non-fatal)");
                }
            }
            Err(e) => {
                tracing::debug!(%token, ?e, "total_supply read failed for resolved launch (MC filter will B-mark-only this one)")
            }
        }
        match ensure_persisted_token_symbol(rpc, store, token, token_addr, gmgn_api_key).await {
            Ok(()) => {}
            Err(e) => {
                tracing::debug!(%token, ?e, "token_symbol persist failed (non-fatal)")
            }
        }
        return Ok(Some(launch));
    }
    Ok(None)
}

/// Backward-compatible single-factory entry point, kept for any external
/// caller (e.g. ad-hoc bins) that only wants the historical V3-only
/// behavior without receipt extraction. `leader_watcher` itself now calls
/// [`resolve_route`] directly.
pub async fn resolve_launch(
    rpc: &str,
    factory: Address,
    store: &Store,
    token: &str,
) -> Result<Option<TokenLaunch>> {
    let token = token.to_ascii_lowercase();
    if let Some(existing) = store.get_launch(&token).await? {
        return Ok(Some(existing));
    }
    let token_addr: Address = token
        .parse()
        .map_err(|_| anyhow!("unparseable token address '{token}'"))?;
    let weth_addr: Address = detector::WETH
        .parse()
        .expect("WETH const is a valid address");
    factory_scan_v3(rpc, factory, store, &token, token_addr, weth_addr, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0x00000000000000000000000000000000000abc";

    /// The genesis-spanning `Initialize` lookup is ~1.7s, so a pool whose key
    /// is genuinely unfindable must not re-pay it on every sighting — but the
    /// budget has to allow more than one try, since the common failure is a
    /// transient RPC error.
    #[test]
    fn pool_key_fetch_attempts_are_bounded_per_pool() {
        let pool = "0xbounded00000000000000000000000000000000000000000000000000000001";
        for attempt in 1..=MAX_POOL_KEY_FETCH_ATTEMPTS {
            assert!(
                claim_pool_key_attempt(pool),
                "attempt {attempt} should be within budget"
            );
        }
        assert!(
            !claim_pool_key_attempt(pool),
            "budget must be exhausted after {MAX_POOL_KEY_FETCH_ATTEMPTS} attempts"
        );
    }

    /// Budgets are per pool — one unresolvable pool must not starve another.
    #[test]
    fn pool_key_fetch_budget_is_not_shared_between_pools() {
        let spent = "0xbounded00000000000000000000000000000000000000000000000000000002";
        let fresh = "0xbounded00000000000000000000000000000000000000000000000000000003";
        for _ in 0..MAX_POOL_KEY_FETCH_ATTEMPTS {
            claim_pool_key_attempt(spent);
        }
        assert!(!claim_pool_key_attempt(spent));
        assert!(claim_pool_key_attempt(fresh));
    }

    #[test]
    fn route_to_launch_builds_a_launch_for_v3_routes() {
        let route = RouteDescriptor::v3(
            "0xpool".into(),
            true,
            10_000,
            ResolveSource::Receipt,
            RouteConfidence::Inferred,
        );
        let launch = route_to_launch(TOKEN, &route).expect("v3 route should produce a launch");
        assert_eq!(launch.token_address, TOKEN);
        assert_eq!(launch.pool_address, "0xpool");
        assert!(launch.weth_is_token0);
        assert_eq!(launch.fee_tier, 10_000);
    }

    #[test]
    fn route_to_launch_is_none_for_non_v3_routes() {
        let route = RouteDescriptor::v2("0xpair".into(), Some(false), ResolveSource::Receipt);
        assert!(route_to_launch(TOKEN, &route).is_none());
        let route = RouteDescriptor::v4(None, ResolveSource::Receipt, RouteConfidence::Observed);
        assert!(route_to_launch(TOKEN, &route).is_none());
    }

    #[test]
    fn outcome_for_route_dispatches_executable_vs_observed() {
        let v3 = RouteDescriptor::v3(
            "0xpool".into(),
            false,
            3_000,
            ResolveSource::Cache,
            RouteConfidence::Verified,
        );
        assert!(matches!(
            outcome_for_route(TOKEN, v3),
            ResolveOutcome::Executable(_, _)
        ));

        let v2 = RouteDescriptor::v2("0xpair".into(), None, ResolveSource::Receipt);
        assert!(matches!(
            outcome_for_route(TOKEN, v2),
            ResolveOutcome::Observed(_)
        ));
    }

    /// V4 remains `Observed` at resolve time — live promotion is the
    /// watcher's job after cold-sim authorization + a verified plan.
    #[test]
    fn outcome_for_route_keeps_v4_observed_for_watcher_promotion() {
        let v4 = RouteDescriptor::v4(
            Some("0xpoolid".into()),
            ResolveSource::Receipt,
            RouteConfidence::Verified,
        );
        assert!(matches!(
            outcome_for_route(TOKEN, v4),
            ResolveOutcome::Observed(_)
        ));
        assert!(route_to_launch(
            TOKEN,
            &RouteDescriptor::v4(None, ResolveSource::Receipt, RouteConfidence::Observed)
        )
        .is_none());
    }
}
