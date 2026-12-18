//! Venue-agnostic route model (2026-07-24 plan: "Production-Grade
//! Venue-Agnostic Copytrade").
//!
//! `copytrade::resolve` used to assume every leader buy landed on a single
//! hardcoded Uniswap V3 factory's WETH pool. That assumption silently
//! dropped real trades whose route used a different V3 deployment, a
//! Uniswap V2 pair, or a V4 `PoolManager` pool. This module gives those
//! routes a typed, persistable identity (a [`RouteDescriptor`]) instead of
//! collapsing every venue into `TokenLaunch`'s V3-only shape, and a small
//! process-local cache so a known token's route never needs re-discovery
//! RPCs on the hot path.
//!
//! Scope note (2026-07-30): V3 and V4 have live execute paths; V2 now has a
//! live path gated by `control.copy_allow_v2` (RadarSwapperV2 + revm pre-trade
//! sim). Detection + Layer B marks remain available regardless of the toggle.

pub mod abi;
pub mod cache;
pub mod descriptor;
pub mod extract;
pub mod indexer;
pub mod launchpad;
pub mod path_link;
pub mod plan_sim;
pub mod plan_source;
pub mod pool_key;
pub mod quote;
pub mod route_plan;
pub mod sim;
pub mod swap_legs;
pub mod v2_sim;

pub use abi::{encode_execute, plan_to_hops, Hop, RadarSwapperV4};
pub use cache::RouteCache;
pub use descriptor::{ResolveSource, RouteConfidence, RouteDescriptor, VenueKind};
pub use extract::{extract_amm_route_from_receipt, v4_swap_candidates, V4SwapCandidate};
pub use launchpad::{classify_revert, GateShape, EXTERNAL_BUYS_DISABLED};
pub use path_link::{fundable_inputs, link_path, plan_from_legs};
pub use plan_sim::{simulate_route_plan, PlanSimCfg, PlanSimResult, SimStateCache};
pub use plan_source::{
    build_route_plan, exit_plan_from_context, plan_from_context, resolve_pool_context,
};
pub use pool_key::{classify_hook, hook_flags, parse_pool_manager, HookRisk, PoolKey};
pub use quote::mark_price_weth;
pub use route_plan::{
    HopVenue, PlanHop, PlanRejection, RoutePlan, RoutePlanRecord, MAX_HOPS,
    ROUTE_PLAN_SCHEMA_VERSION,
};
pub use sim::{
    simulate_v4_round_trip, CallOutcome, V4SimFailure, V4SimOutput, V4SimParams, V4SimStep,
};
pub use swap_legs::{
    amm_pools_missing_tokens, extract_swap_legs, LegExtraction, LegVenue, PoolContext, SwapLeg,
};
pub use v2_sim::{
    simulate_v2_round_trip, V2SimFailure, V2SimOutput, V2SimParams, V2SimStep,
};
