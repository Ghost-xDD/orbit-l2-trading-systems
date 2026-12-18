//! Launchpad-gated V4 entrypoint **detection** (design
//! `docs/superpowers/v4-execution/2026-07-29-launchpad-entrypoint-execution-design.md`).
//!
//! Phase 1 execution (adapter via unlocker `buyFor`) was cancelled: `buyFor`
//! is `OnlyStockRip`-gated and StockRip is an NFT-acquisition marketplace, not
//! a swap router. This module inventories gated misses; it never executes them.
//!
//! Detection is deliberately *proactive* (design amendment A1): the leader's
//! own successful tx tells us the execution surface before we simulate
//! anything. Our sim's job is authorization of the generic path, not
//! classification of gated families.

pub mod fingerprint;
pub mod registry;
pub mod revert;
pub mod surface;

pub use fingerprint::{code_contains_gate_selector, family_hash, CodeCache, CodeFingerprint};
pub use registry::{
    classify_surface, gate_state_from_shape, FamilyClassCache, GateState, SurfaceClass,
};
pub use revert::{classify_revert, GateShape, EXTERNAL_BUYS_DISABLED};
pub use surface::{surface_from_receipt, v4_swap_senders, ExecutionSurface};
