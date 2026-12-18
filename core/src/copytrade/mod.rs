//! Copytrade entry head (2026-07-23 pivot) — follows a hand-picked roster of
//! proven wallets instead of scoring every launch. See
//! `docs/superpowers/plans/2026-07-23-copytrade-follower.md` for the full
//! design; this module is the "new head" bolted onto the unchanged execution
//! body (`execution::manager`/`executor`/`paper`/`store`/`safety`).
//!
//! - [`roster`] — the `leaders` table + its in-memory mirror (`RosterState`).
//! - [`resolve`] — `resolve_launch` (Seam 3): bare token address -> `TokenLaunch`.
//! - [`filters`] — dust + per-leader MC-window classification.
//! - [`shadow`] — the two-layer fill-quality shadow measurement.
//! - [`watcher`] — the supervised task tying all of the above together: WS
//!   subscription -> decode buy/sell -> filter -> `copy_enter` /
//!   `ManagerCommand::LeaderSell`.

pub mod cluster;
pub mod feed;
pub mod feed_decode;
pub mod filters;
pub mod resolve;
pub mod roster;
pub mod shadow;
pub mod watcher;

use crate::config::Config;
use crate::control::{ControlState, ExecMode};
use crate::execution::executor::NonceManager;
use crate::execution::paper::Fill;
use crate::execution::wallet::HotWallet;
use crate::execution::{self, EntryLeader, ManagerRegistry, PaperEnterError};
use crate::store::Store;
use crate::types::LeaderConfig;
use std::sync::Arc;
use tokio::sync::broadcast;

/// Base units per whole token/WETH, assuming 18 decimals — same assumption
/// the rest of this codebase makes everywhere (see `chain::token_total_supply`'s
/// doc comment).
pub const WEI_PER_ETHER: f64 = 1e18;

pub fn weth_to_wei(weth: f64) -> u128 {
    (weth.max(0.0) * WEI_PER_ETHER) as u128
}

/// What [`copy_enter`] actually did — a real position (paper or live), or a
/// confirm-mode proposal parked for a human decision (B2, 2026-07-26 plan).
/// A dedicated enum rather than overloading the return `i64` because the
/// caller (`copytrade::watcher::handle_buy`) needs to link `leader_trades`
/// to a *position* in one case and to a *pending entry* in the other — two
/// different columns, never both.
#[derive(Debug, Clone, Copy)]
pub enum CopyEntryOutcome {
    /// A position was actually opened. `ws_to_tx_sent_ms` (A6) is `Some`
    /// only for a live entry — always `None` for paper, which sends nothing.
    Opened {
        position_id: i64,
        ws_to_tx_sent_ms: Option<i64>,
    },
    /// Confirm mode: parked awaiting `/control/approve`, no position yet.
    Proposed { pending_id: i64 },
}

/// Open a copy position sized per `leader.size_weth` and attribute it to
/// that leader, dispatching on `control.mode()` (A1, 2026-07-26
/// copytrade-paper-to-live plan) the same way `pipeline::run` does for the
/// scanner path:
///
/// - [`ExecMode::Paper`] — simulate, unchanged from before this dispatch
///   existed.
/// - [`ExecMode::Auto`] — B1: if a live wallet/nonce manager was threaded
///   through (`wallet.is_some()`), open a real on-chain position via
///   [`execution::copy_live_enter`]. If not (no `HOT_WALLET_KEY` configured),
///   refuse loudly rather than silently falling back to paper — same
///   precedent as the scanner path's `pipeline::run`.
/// - [`ExecMode::Confirm`] — B2: park the signal as a `pending_entries` row
///   (`execution::propose_copy_entry`) instead of entering directly. A human
///   approval later calls `execution::copy_live_enter` with this same
///   `pool_address`/`weth_is_token0`/leader address (see
///   `server::approve_entry`'s copytrade branch) — this is "route the
///   proposal through the same entry function B1 builds" (B2's own wording).
///
/// Also re-checks `control.entries_allowed()` (A2) right here, at the point
/// of actually persisting/spawning — `copytrade::watcher` already checks it
/// once before running the gate, but that is a check-then-act race; an
/// operator engaging the kill switch in the gap between that check and this
/// call must still block the entry, not let it land. Entry ownership is
/// written atomically with the position so concurrent leader buys cannot
/// open duplicate positions.
#[allow(clippy::too_many_arguments)]
pub async fn copy_enter(
    token_address: &str,
    pool_address: &str,
    weth_is_token0: bool,
    leader: &LeaderConfig,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &Arc<ControlState>,
    registry: &ManagerRegistry,
    wallet: Option<&(HotWallet, NonceManager)>,
    entry_mc_weth: Option<f64>,
    fill: Fill,
    arrival_ms: i64,
) -> Result<CopyEntryOutcome, PaperEnterError> {
    let mode = copy_entry_gate(control)?;
    let is_tp_half_hold = leader.exit_mode == "tp_half_hold";
    let entry_leader = EntryLeader {
        address: &leader.address,
        exit_policy: leader.exit_policy_str(),
        personal_tp_mult: is_tp_half_hold.then_some(leader.personal_tp_mult),
        personal_tp_pct: is_tp_half_hold.then_some(leader.personal_tp_pct),
        // Applies to every exit policy, not just `tp_half_hold` — the
        // time-decay backstop is shared (see `ExitParams::with_position_overrides`).
        max_hold_secs: leader.max_hold_secs,
        stop_loss_enabled: leader.stop_loss_enabled,
        cluster_peer_wallet: None,
    };

    if mode == ExecMode::Confirm {
        let pending_id = execution::propose_copy_entry(
            token_address,
            pool_address,
            weth_is_token0,
            &leader.address,
            store,
            events,
            entry_mc_weth,
            leader.size_weth,
        )
        .await?;
        tracing::info!(pending_id, token = %token_address, leader = %leader.handle, "copytrade entry proposed (confirm mode)");
        return Ok(CopyEntryOutcome::Proposed { pending_id });
    }

    if mode == ExecMode::Auto {
        let Some((hw, nonce)) = wallet else {
            tracing::error!(
                mode = "auto",
                "control.mode() is 'auto' but no live wallet is configured (HOT_WALLET_KEY unset); refusing rather than silently paper-trading"
            );
            return Err(PaperEnterError::LiveNotSupported("auto"));
        };
        let (id, ws_to_tx_sent_ms) = execution::copy_live_enter(
            token_address,
            pool_address,
            weth_is_token0,
            entry_leader,
            cfg,
            store,
            events,
            control,
            registry,
            hw,
            nonce,
            weth_to_wei(leader.size_weth),
            entry_mc_weth,
            arrival_ms,
        )
        .await?;
        tracing::info!(position = id, token = %token_address, leader = %leader.handle, size_weth = leader.size_weth, ws_to_tx_sent_ms, "copytrade position opened (LIVE)");
        return Ok(CopyEntryOutcome::Opened {
            position_id: id,
            ws_to_tx_sent_ms: Some(ws_to_tx_sent_ms),
        });
    }

    let id = execution::paper_enter_with_fill(
        token_address,
        cfg,
        store,
        events,
        control,
        registry,
        fill,
        None,
        None,
        entry_mc_weth,
        Some(entry_leader),
    )
    .await?;
    tracing::info!(position = id, token = %token_address, leader = %leader.handle, size_weth = leader.size_weth, "copytrade position opened (paper)");
    Ok(CopyEntryOutcome::Opened {
        position_id: id,
        ws_to_tx_sent_ms: None,
    })
}

/// The A1/A2 gate `copy_enter` re-checks immediately before it would
/// persist/spawn/propose anything: kill switch first (it outranks mode
/// entirely, same precedence as everywhere else in the codebase), then
/// mode. Returns the mode the caller should act on so it stays a pure,
/// unit-testable function of `&ControlState` alone — `Auto`'s "no wallet
/// configured" refusal depends on the wallet param and so lives in
/// `copy_enter` itself, right after this call. Every mode passes through
/// as of B2 (2026-07-26 plan) — `Confirm` used to refuse here before B2
/// built it a real proposal path.
fn copy_entry_gate(control: &ControlState) -> Result<ExecMode, PaperEnterError> {
    if !control.entries_allowed() {
        return Err(PaperEnterError::Killed);
    }
    Ok(control.mode())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ControlState;

    #[test]
    fn weth_to_wei_pure() {
        assert_eq!(weth_to_wei(0.0075), 7_500_000_000_000_000);
        assert_eq!(weth_to_wei(0.0), 0);
        assert_eq!(weth_to_wei(-1.0), 0);
    }

    #[test]
    fn gate_allows_paper_mode() {
        let control = ControlState::new(ExecMode::Paper, false);
        assert!(matches!(copy_entry_gate(&control), Ok(ExecMode::Paper)));
    }

    #[test]
    fn gate_allows_confirm_mode_through_to_copy_enters_proposal_path() {
        // B2: the gate no longer refuses `confirm` — `copy_enter` proposes
        // instead of entering directly (not unit-testable here without a
        // `Store`/`broadcast::Sender`).
        let control = ControlState::new(ExecMode::Confirm, false);
        assert!(matches!(copy_entry_gate(&control), Ok(ExecMode::Confirm)));
    }

    #[test]
    fn gate_allows_auto_mode_through_to_copy_enters_wallet_check() {
        // B1: the gate itself no longer refuses `auto` — whether it's
        // actually live depends on wallet presence, decided in `copy_enter`
        // (not unit-testable here without a `Store`/`HotWallet`).
        let control = ControlState::new(ExecMode::Auto, false);
        assert!(matches!(copy_entry_gate(&control), Ok(ExecMode::Auto)));
    }

    #[test]
    fn gate_kill_switch_outranks_mode() {
        // Even in `paper` mode — the mode that would otherwise be allowed —
        // the kill switch must still win. This is the A2 precedence rule:
        // killed always outranks mode, never the other way round.
        let control = ControlState::new(ExecMode::Paper, true);
        assert!(matches!(
            copy_entry_gate(&control),
            Err(PaperEnterError::Killed)
        ));

        let control = ControlState::new(ExecMode::Auto, true);
        assert!(matches!(
            copy_entry_gate(&control),
            Err(PaperEnterError::Killed)
        ));
    }
}
