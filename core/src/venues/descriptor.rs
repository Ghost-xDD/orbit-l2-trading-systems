//! Typed route identity shared by the registry, the resolver, and
//! `leader_trades`/`positions` telemetry.

use super::pool_key::PoolKey;
use serde::{Deserialize, Serialize};

/// Which DEX architecture a route's final (target-token) hop trades on.
/// `Unknown` covers routes we can see WETH/token evidence for but cannot
/// attribute to a specific venue family (e.g. an unrecognized swap topic).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VenueKind {
    V2,
    V3,
    V4,
    Unknown,
}

impl VenueKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            VenueKind::V2 => "v2",
            VenueKind::V3 => "v3",
            VenueKind::V4 => "v4",
            VenueKind::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for VenueKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a `RouteDescriptor` came from — persisted alongside it so a
/// dashboard row or a future audit can tell "we already knew this" apart
/// from "we just discovered it from this transaction's own receipt".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveSource {
    /// Warm process-local cache hit — no RPC, no DB round trip.
    Cache,
    /// Loaded from the durable `venue_registry` / `launches` tables.
    Registry,
    /// Extracted directly from the already-fetched transaction receipt this
    /// trade arrived on — the hot-path-preferred source: adds no discovery
    /// RPCs beyond the receipt we fetch unconditionally anyway.
    Receipt,
    /// Legacy fallback: brute-force `getPool` scan across known V3
    /// factories/fee tiers. Kept as a disabled-by-default diagnostic/last
    /// resort (see `Config::copy_allow_factory_scan_fallback`), never the
    /// primary path.
    FactoryScan,
}

impl ResolveSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            ResolveSource::Cache => "cache",
            ResolveSource::Registry => "registry",
            ResolveSource::Receipt => "receipt",
            ResolveSource::FactoryScan => "factory_scan",
        }
    }
}

/// How confident the resolver is that a `RouteDescriptor` is correct.
/// `Verified` routes have been round-tripped against a real on-chain read
/// (e.g. the pool's `token0()`), `Inferred` routes rely on a documented but
/// not chain-verified invariant (e.g. V3's token0<token1 address ordering),
/// and `Observed` routes are "we saw evidence of this venue in the receipt"
/// without enough information to execute against it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteConfidence {
    Verified,
    Inferred,
    Observed,
}

impl RouteConfidence {
    pub fn as_str(&self) -> &'static str {
        match self {
            RouteConfidence::Verified => "verified",
            RouteConfidence::Inferred => "inferred",
            RouteConfidence::Observed => "observed",
        }
    }
}

/// A single-hop route descriptor for the target token's WETH-quoted pool.
///
/// This is deliberately NOT yet the plan's full multi-step `RoutePlan`
/// (`WrapNative -> V3 -> V4 -> PortalConvert`) — every venue this resolver
/// can currently identify trades directly against a WETH-quoted pool in one
/// hop, and modeling multi-hop portal/conversion routes with no adapter
/// able to execute them would add real complexity for zero executable
/// benefit today. The `venue`/`pool`/`pool_id` shape here is intentionally
/// easy to widen into a `Vec<RouteStep>` later without a breaking schema
/// change (see migration `0018`'s `route_json` column, which stores this
/// struct's JSON serialization so the column itself never needs to change
/// shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDescriptor {
    pub venue: VenueKind,
    /// Lowercase hex. The V2 pair / V3 pool address. `None` for V4 (no
    /// per-pool contract address — pools live inside the singleton
    /// `PoolManager`, identified by `pool_id` instead) or `Unknown`.
    pub pool_address: Option<String>,
    /// V4 `PoolId` (32-byte pool key hash), lowercase hex, when known.
    pub pool_id: Option<String>,
    /// True if WETH is `token0` in the pool's ordering (V2/V3 only —
    /// irrelevant for V4, which addresses currencies directly).
    pub weth_is_token0: Option<bool>,
    /// V3 fee tier in hundredths of a bip (e.g. `10000` = 1%). `None` for
    /// V2 (fixed 0.3%, not applicable) and V4 (fee lives in the `PoolKey`,
    /// not modeled yet).
    pub fee_tier: Option<u32>,
    pub resolve_source: ResolveSource,
    pub confidence: RouteConfidence,
    /// V4 only (2026-07-26 plan §4.1). The full `PoolKey` once resolved
    /// (from an `Initialize` log, today) — `None` until then, since a bare
    /// `pool_id` alone is not enough to trade. Every `PoolKey` stored here
    /// MUST have already passed [`PoolKey::verify`] against `pool_id`
    /// before being set; this field is never a source of trust on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_key: Option<PoolKey>,
    /// V4 only. How many distinct V4 pools swapped in the receipt this route
    /// was extracted from. `Some(1)` is a single-hop trade this codebase can
    /// reason about; anything greater is a multi-hop route, which is out of
    /// scope for execution (see the 2026-07-26 plan §10) and which no single
    /// `PoolKey` can describe. Recorded rather than inferred because by the
    /// time a route reaches the gate that cares, the receipt is long gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v4_pool_count: Option<u8>,
}

impl RouteDescriptor {
    pub fn v3(
        pool_address: String,
        weth_is_token0: bool,
        fee_tier: u32,
        source: ResolveSource,
        confidence: RouteConfidence,
    ) -> Self {
        Self {
            venue: VenueKind::V3,
            pool_address: Some(pool_address),
            pool_id: None,
            weth_is_token0: Some(weth_is_token0),
            fee_tier: Some(fee_tier),
            resolve_source: source,
            confidence,
            pool_key: None,
            v4_pool_count: None,
        }
    }

    pub fn v2(pool_address: String, weth_is_token0: Option<bool>, source: ResolveSource) -> Self {
        Self {
            venue: VenueKind::V2,
            pool_address: Some(pool_address),
            pool_id: None,
            weth_is_token0,
            fee_tier: None,
            resolve_source: source,
            confidence: if weth_is_token0.is_some() {
                RouteConfidence::Verified
            } else {
                RouteConfidence::Observed
            },
            pool_key: None,
            v4_pool_count: None,
        }
    }

    /// `confidence` lets the caller promote past the historical hardcoded
    /// `Observed` cap (2026-07-26 plan §2.8/Phase 0): once
    /// `V4_SWAP_TOPIC0` is matched against a log actually emitted by the
    /// *configured* `PoolManager` address (not just an offline keccak
    /// guess), the route is `Verified` at the topic/venue level even before
    /// a `PoolKey` is resolved. Never pass `Verified` without that address
    /// check — see `extract::extract_route_from_receipt`.
    pub fn v4(pool_id: Option<String>, source: ResolveSource, confidence: RouteConfidence) -> Self {
        Self {
            venue: VenueKind::V4,
            pool_address: None,
            pool_id,
            weth_is_token0: None,
            fee_tier: None,
            resolve_source: source,
            confidence,
            pool_key: None,
            v4_pool_count: None,
        }
    }

    /// Attach a `PoolKey` that has already been [`PoolKey::verify`]-ed
    /// against this route's `pool_id`. Panics in debug builds if the caller
    /// tries to attach an unverified key — this method is the only place a
    /// `pool_key` should ever be set, precisely so that invariant is
    /// enforced in one place (§4.1's "anti-hardcode check").
    pub fn with_verified_pool_key(mut self, key: PoolKey) -> Self {
        debug_assert!(
            self.pool_id
                .as_deref()
                .and_then(|id| id.parse().ok())
                .map(|id| key.verify(id))
                .unwrap_or(false),
            "with_verified_pool_key called with a key that doesn't reproduce pool_id"
        );
        self.pool_key = Some(key);
        self
    }

    /// Record how many distinct V4 pools swapped in the originating receipt.
    pub fn with_v4_pool_count(mut self, count: usize) -> Self {
        self.v4_pool_count = Some(count.min(u8::MAX as usize) as u8);
        self
    }

    /// True when the originating receipt showed more than one distinct V4
    /// pool — i.e. the leader's trade was routed through intermediate hops
    /// that no single-hop `PoolKey` can represent.
    pub fn is_v4_multi_hop(&self) -> bool {
        self.v4_pool_count.is_some_and(|n| n > 1)
    }

    pub fn unknown(source: ResolveSource) -> Self {
        Self {
            venue: VenueKind::Unknown,
            pool_address: None,
            pool_id: None,
            weth_is_token0: None,
            fee_tier: None,
            resolve_source: source,
            confidence: RouteConfidence::Observed,
            pool_key: None,
            v4_pool_count: None,
        }
    }

    /// True for venues with a full quote/simulate/execute adapter today.
    /// Drives whether `resolve::resolve_route` returns an `Executable`
    /// outcome (proceeds to `copy_enter`) or an `Observed` one (recorded,
    /// alertable, never copied) — see `venues` module doc comment.
    pub fn is_executable(&self) -> bool {
        matches!(self.venue, VenueKind::V3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_hop_needs_more_than_one_pool() {
        let route = || RouteDescriptor::v4(None, ResolveSource::Receipt, RouteConfidence::Observed);
        // Unknown hop count must not read as multi-hop — every route persisted
        // before this field existed deserializes to `None`.
        assert!(!route().is_v4_multi_hop());
        assert!(!route().with_v4_pool_count(1).is_v4_multi_hop());
        assert!(route().with_v4_pool_count(3).is_v4_multi_hop());
    }

    /// `route_json` rows written before `v4_pool_count` existed must still
    /// deserialize — the column is populated from this struct on every venue.
    #[test]
    fn deserializes_a_route_json_without_the_hop_count() {
        let json = serde_json::json!({
            "venue": "v4",
            "pool_address": null,
            "pool_id": "0xabc",
            "weth_is_token0": null,
            "fee_tier": null,
            "resolve_source": "receipt",
            "confidence": "observed"
        });
        let route: RouteDescriptor =
            serde_json::from_value(json).expect("legacy route_json must still parse");
        assert_eq!(route.venue, VenueKind::V4);
        assert_eq!(route.v4_pool_count, None);
    }
}
