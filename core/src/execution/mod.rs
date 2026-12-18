//! Execution phase — the trading layer (paper first, live later).
//!
//! Milestone 1 lives here: the paper [`paper`] fill engine and the position
//! [`manager`] (exit engine + rug watchers). Entries (M4) and the real
//! on-chain executor (M3) will be added as sibling modules.

pub mod entry;
pub mod executor;
pub mod manager;
pub mod paper;
pub mod rebalance;
pub mod route;
pub mod treasury;
pub mod v4_paper;
pub mod wallet;

use crate::chain;
use crate::config::Config;
use crate::control::ControlState;
use crate::safety::bytecode::{classify_bytecode, BytecodeVerdict};
use crate::safety::simulate::{simulate_round_trip, SimParams};
use crate::store::Store;
use crate::types::{NewOrder, Position, TokenLaunch};
use crate::venues::pool_key::parse_pool_manager;
use crate::venues::route_plan::{HopVenue, RoutePlanRecord, ROUTE_PLAN_SCHEMA_VERSION};
use alloy::primitives::{Address, U256};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc, oneshot};

/// Events broadcast on `/ws` for the trading layer. Tagged with an `event`
/// field so consumers can distinguish them from the Phase-1 launch/verdict/score
/// messages (which carry no such field) and ignore any they don't handle.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PositionEvent {
    PositionOpened {
        position_id: i64,
        token_address: String,
        mode: String,
        entry_price_weth: f64,
        size_tokens: f64,
        size_weth_in: f64,
    },
    Laddered {
        position_id: i64,
        token_address: String,
        stage: i32,
        sold_tokens: f64,
        weth_received: f64,
        reason: &'static str,
    },
    RugTriggered {
        position_id: i64,
        token_address: String,
        reason: &'static str,
    },
    Exited {
        position_id: i64,
        token_address: String,
        reason: &'static str,
        weth_out: f64,
        size_weth_in: f64,
        pnl_weth: f64,
    },
    /// A confirmation add (M4 Task 4.2) landed on an already-open scout.
    ConfirmAdd {
        position_id: i64,
        token_address: String,
        added_tokens: f64,
        added_weth: f64,
        new_size_tokens: f64,
        new_size_weth_in: f64,
    },
    /// A TP1-continuation add (`Config::tp1_add_reinvest_pct`) landed right
    /// after a TP1 rung sold — self-funded from that rung's own proceeds.
    Tp1Add {
        position_id: i64,
        token_address: String,
        added_tokens: f64,
        added_weth: f64,
        new_size_tokens: f64,
        new_size_weth_in: f64,
    },
    /// Confirm mode (Task 4.4): an entry signal qualified but, instead of
    /// auto-entering, was parked as a `pending_entries` row awaiting a human
    /// approve/reject via `POST /control/approve` or `/control/reject`.
    EntryProposed {
        pending_id: i64,
        token_address: String,
        score: Option<i32>,
        funding_sources: Option<i32>,
        size_weth: f64,
        /// B2 (2026-07-26 plan): `Some` (the leader's address) for a
        /// copytrade-sourced proposal (`propose_copy_entry`), `None` for a
        /// scanner-sourced one (`propose_entry`) — lets a Telegram/dashboard
        /// consumer tell the two apart without a second lookup.
        leader: Option<String>,
    },
    /// The human's decision on a proposed entry. `position_id` is `Some` only
    /// on approval (the resulting paper position).
    EntryDecided {
        pending_id: i64,
        token_address: String,
        approved: bool,
        position_id: Option<i64>,
    },
    /// V4 paper position lifecycle (`execution::v4_paper`, 2026-07-26 plan
    /// Phase 2). Deliberately DISTINCT variants/tags from
    /// `PositionOpened`/`Laddered`/`RugTriggered`/`Exited` above, not a
    /// reuse of them with a bolted-on venue field — even though, as of C0
    /// (migration `0029`), `position_id` here IS a `positions.id` in the
    /// same id-space as every other variant (V4 paper used to live in its
    /// own `v4_paper_positions` table with a separate id-space; that table
    /// is now retired). Kept as separate tags anyway: a consumer still
    /// needs to know a row is V4-paper-only (e.g. before trying
    /// `/control/force-close`, which assumes a V3-shaped live-capable
    /// position) — that's a venue/capability distinction, not an id-space
    /// one anymore, but the same separate-tag mechanism still carries it.
    V4PositionOpened {
        position_id: i64,
        token_address: String,
        entry_price_weth: f64,
        size_tokens: f64,
        size_weth_in: f64,
    },
    V4Laddered {
        position_id: i64,
        token_address: String,
        stage: i32,
        sold_tokens: f64,
        weth_received: f64,
        reason: &'static str,
    },
    V4RugTriggered {
        position_id: i64,
        token_address: String,
        reason: &'static str,
    },
    V4Exited {
        position_id: i64,
        token_address: String,
        reason: &'static str,
        weth_out: f64,
        size_weth_in: f64,
        pnl_weth: f64,
    },
    /// First sighting of a gated launchpad family with no adapter. Self-sufficient
    /// for an adapter author — carries the surface fields they'd otherwise
    /// re-derive from prod SQL.
    LaunchpadSurfaceDiscovered {
        family_hash: String,
        tx_to: String,
        selector: String,
        unlocker: Option<String>,
        hooks: Vec<String>,
        example_tx: String,
        gate_state: String,
    },
}

/// A command sent to a specific position's running manager task (see
/// `manager::spawn_manager`). Distinct from [`PositionEvent`] (a broadcast
/// notification anyone can observe) — this is a directed instruction the
/// manager task itself must act on because it's the sole owner of the
/// position's mutable in-memory state (`persist()` always writes absolute
/// totals, so any other writer risks being silently overwritten on the next
/// tick — see `Store::add_to_position`'s doc comment).
#[derive(Debug)]
pub enum ManagerCommand {
    /// Task 4.2: buy `weth_in_wei` more and fold it into the open position.
    /// `reply` carries whether the add actually landed (`true`) or failed
    /// (sim error, store error, or the position had already closed —
    /// `false`) — see `manager::manage_position`'s handling. The pipeline
    /// awaits this before marking its fire-once flag (Bugbot review,
    /// 2026-07-13): a failed attempt must be retryable at the next
    /// checkpoint, not silently burned on the mere fact that the command was
    /// *delivered*.
    ConfirmAdd {
        weth_in_wei: u128,
        reply: oneshot::Sender<bool>,
    },
    /// Admin force-close (`POST /control/force-close`): sell out of the
    /// position right now regardless of what the exit policy would otherwise
    /// decide — for an operator who wants out of a position that looks stuck
    /// (retrying a failing exit, or just one they want closed immediately).
    /// `reply` carries the outcome once the manager resolves it — see
    /// [`ForceCloseOutcome`]. Reuses the exact same `do_sell`/slippage-ladder
    /// path a normal `SellAll` uses, so a genuinely healthy sell completes on
    /// the very next tick; a token that's actually unsellable still walks the
    /// existing bounded give-up (`EXIT_GIVEUP_SECS`) instead of hanging the
    /// command forever.
    ForceClose {
        reply: oneshot::Sender<ForceCloseOutcome>,
    },
    /// Copytrade exit mirror (2026-07-23 pivot,
    /// docs/superpowers/plans/2026-07-23-copytrade-follower.md "Seam 2"): a
    /// roster leader sold this token, so mirror `pct`% of our own remaining
    /// size out right now. No reply — fire-and-forget from
    /// `copytrade::watcher`'s perspective, same as a normal price-driven
    /// exit; the manager logs/broadcasts exactly like any other
    /// `SellPortion`/`SellAll`. Backstop exits (stop-loss, trailing,
    /// `max_hold`, rug) stay active underneath regardless — a missed or
    /// no-op `LeaderSell` (e.g. the position already closed) never strands
    /// a position. M1 always sends `pct: 100` (a full-exit mirror) — see
    /// `copytrade::watcher`'s doc comment for why proportional partial-sell
    /// mirroring is deferred (it needs tracking the leader's own remaining
    /// position size, which this milestone doesn't attempt).
    LeaderSell { pct: u8 },
}

/// Result of an admin force-close, delivered once the position's manager
/// resolves the request (see `ManagerCommand::ForceClose`).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ForceCloseOutcome {
    /// The sell filled; the position is now closed.
    Closed { weth_out: f64, pnl_weth: f64 },
    /// The sell kept failing until the bounded give-up fired; the position is
    /// closed-dirty (`exit_unsellable`) with any remaining tokens still in
    /// the swapper, recoverable via `sweepToken`.
    GaveUp { weth_out: f64 },
}

/// Process-wide directory of running position managers, keyed by durable
/// position id. Token addresses are not manager identity: copytrade can hold
/// the same token for different leaders, and routing by token can close or add
/// to the wrong position.
#[derive(Clone, Default)]
pub struct ManagerRegistry {
    inner: Arc<Mutex<HashMap<i64, mpsc::Sender<ManagerCommand>>>>,
}

impl ManagerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(&self, position_id: i64, tx: mpsc::Sender<ManagerCommand>) {
        self.inner.lock().unwrap().insert(position_id, tx);
    }

    fn unregister(&self, position_id: i64) {
        self.inner.lock().unwrap().remove(&position_id);
    }

    /// Best-effort: `false` means there was no reachable manager for this
    /// position (never registered yet, already closed, or its command queue
    /// is full) — the caller treats that exactly like a skipped checkpoint.
    pub fn try_send(&self, position_id: i64, cmd: ManagerCommand) -> bool {
        let tx = self.inner.lock().unwrap().get(&position_id).cloned();
        match tx {
            Some(tx) => tx.try_send(cmd).is_ok(),
            None => false,
        }
    }
}

/// Exposure inputs shared by every entry gate that opens (or adds to) a
/// position: the automated entry path (Task 4.1/4.3), the confirmation add
/// (Task 4.2), and the confirm-mode approval path (Task 4.4, `server::
/// approve_entry`) — moved here (was pipeline-local) so `server.rs` can reuse
/// it instead of approving with no exposure check at all (Bugbot review,
/// 2026-07-13). Returns every open position, plus the resulting snapshot for
/// `token_address`. Remaining cost basis = `size_weth_in - weth_out` summed
/// over open positions; the daily-loss breaker reads realized PnL over the
/// trailing 24h.
pub async fn exposure_snapshot_for(
    store: &Store,
    token_address: &str,
) -> (Vec<Position>, entry::ExposureSnapshot) {
    let open = store.open_positions().await.unwrap_or_default();
    let at_risk = |ps: &[Position]| -> f64 {
        ps.iter()
            .map(|p| (p.size_weth_in - p.weth_out).max(0.0))
            .sum()
    };
    let realized_24h = store.realized_pnl_since(86_400).await.unwrap_or(0.0);
    let snapshot = entry::ExposureSnapshot {
        open_count: open.len() as u32,
        total_at_risk_weth: at_risk(&open),
        token_at_risk_weth: at_risk(
            &open
                .iter()
                .filter(|p| p.token_address == token_address)
                .cloned()
                .collect::<Vec<_>>(),
        ),
        realized_pnl_window_weth: realized_24h,
    };
    (open, snapshot)
}

/// Serialize + broadcast a position event (best-effort, like the pipeline's
/// `persist_and_broadcast`: a send with no live `/ws` receivers is a no-op).
pub fn broadcast_event(events: &broadcast::Sender<String>, ev: &PositionEvent) {
    match serde_json::to_string(ev) {
        Ok(json) => {
            let _ = events.send(json);
        }
        Err(e) => tracing::error!(?e, "failed to serialize position event"),
    }
}

/// Pick the RPC endpoint the same way the pipeline/outcome tracker do: prefer
/// Alchemy, fall back to the public RPC when the Alchemy URL is unset/empty.
pub fn pick_rpc(cfg: &Config) -> String {
    if cfg.alchemy_rpc.contains("REPLACE") || cfg.alchemy_rpc.is_empty() {
        cfg.public_rpc.clone()
    } else {
        cfg.alchemy_rpc.clone()
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Same clock as `copytrade::watcher`'s private `now_unix_ms` — kept as a
/// separate copy rather than shared, since the two callers are in different
/// modules and this is a one-line `SystemTime` read, not logic worth a
/// shared abstraction.
pub(crate) fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The result of reconciling a recovered position against reality on boot.
/// Paper positions have no on-chain balance, so there is nothing to reconcile.
#[derive(Debug, Clone, PartialEq)]
pub enum Reconciliation {
    /// Paper positions have no on-chain balance to check.
    NothingToReconcile,
    /// Live position's on-chain balance matches its recorded size — safe to
    /// resume normal management.
    Match,
    /// The swapper holds materially fewer tokens than the position record
    /// expects (sold out from under us, or a send never actually landed
    /// despite the position record saying otherwise). Caller should NOT
    /// resume a manager (there's effectively nothing left to manage) and
    /// should mark the position closed with this as the reason.
    MissingBalance,
    /// The swapper holds materially MORE tokens than the position record
    /// expects. Caller should still resume the manager (a "managed exit" —
    /// the exit engine can still sell the recorded size) but alert, since
    /// this is an anomaly worth a human look.
    UnexpectedBalance,
}

/// Pure verdict returned by [`classify_recon`] — kept distinct from
/// [`Reconciliation`] so the pure comparison logic is unit-testable with no
/// RPC, while `Reconciliation` retains its paper-mode `NothingToReconcile`
/// variant that has no equivalent here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ReconVerdict {
    Match,
    MissingBalance,
    UnexpectedBalance,
}

/// Compare a position's expected token size against the on-chain balance the
/// swapper actually holds. Pure so it's unit-testable; `tol_frac` (a fraction,
/// e.g. `0.05` for 5%) absorbs rounding between the f64 size and the raw
/// balance AND — critically — the fee-on-transfer / tax gap between a buy's
/// pre-send estimate (what the position record stores) and the tokens that
/// actually landed. Too tight a tolerance misclassifies a healthy taxed
/// position as `MissingBalance` and force-closes it at a fabricated 100% loss
/// (docs/BUGS.md #3), so the caller sources this from `recon_tolerance_bps`.
pub fn classify_recon(expected_tokens: f64, onchain_tokens: f64, tol_frac: f64) -> ReconVerdict {
    let tol = (expected_tokens.max(onchain_tokens)) * tol_frac;
    if (expected_tokens - onchain_tokens).abs() <= tol.max(1.0) {
        ReconVerdict::Match
    } else if onchain_tokens + tol < expected_tokens {
        ReconVerdict::MissingBalance
    } else {
        ReconVerdict::UnexpectedBalance
    }
}

/// Delay before the confirmation re-read on a borderline `MissingBalance`
/// verdict (see [`reconcile`]). Short enough not to meaningfully slow boot
/// recovery, long enough to clear a transiently-mid-settlement read.
const RECON_RECONFIRM_DELAY: std::time::Duration = std::time::Duration::from_secs(3);

/// Read an ERC-20 token balance (18-decimal whole tokens) held at `custody`.
/// Shared by venue-aware reconciliation and live sell capping.
async fn token_balance_at(rpc: &str, token: Address, custody: Address) -> anyhow::Result<f64> {
    let provider = crate::chain::http_provider(rpc)?;
    let erc = crate::chain::IERC20::new(token, &provider);
    let raw_balance = erc.balanceOf(custody).call().await?._0;
    Ok(raw_balance.to_string().parse::<f64>().unwrap_or(0.0) / 1e18)
}

/// Reconcile a recovered position on boot. Paper mode: always
/// `NothingToReconcile`. Live mode: resolve the position's [`route::PositionRoute`],
/// read the venue custody balance via [`route::PositionRoute::custody_address`], and
/// compare against the recorded token size with tolerance from
/// `recon_tolerance_bps`.
///
/// A malformed or missing V4 route is an explicit error — never silently
/// reinterpreted as V3 custody. The `MissingBalance` verdict is destructive
/// and irreversible — it closes the position recording a 100% loss and never
/// resumes a manager — so before committing to it we take a second balance
/// read after a short pause and only keep the verdict if it still holds. A
/// single borderline/stale sample can no longer fabricate a total loss on a
/// healthy position (docs/BUGS.md #3).
pub async fn reconcile(
    cfg: &Config,
    store: &Store,
    position: &Position,
) -> anyhow::Result<Reconciliation> {
    if position.mode != "live" {
        return Ok(Reconciliation::NothingToReconcile);
    }
    let route = route::PositionRoute::from_position(cfg, store, position)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "cannot resolve route for live position {}: {e}",
                position.id
            )
        })?;
    let custody = route.custody_address(cfg).map_err(|e| {
        anyhow::anyhow!(
            "cannot resolve custody for live position {}: {e}",
            position.id
        )
    })?;
    let token = match &route {
        route::PositionRoute::V2 { token, .. }
        | route::PositionRoute::V3 { token, .. }
        | route::PositionRoute::V4 { token, .. } => *token,
    };
    let rpc = pick_rpc(cfg);
    let tol_frac = cfg.recon_tolerance_bps as f64 / 10_000.0;

    let read_balance = || async { token_balance_at(&rpc, token, custody).await };

    let onchain_tokens = read_balance().await?;
    let mut verdict = classify_recon(position.size_tokens, onchain_tokens, tol_frac);

    if verdict == ReconVerdict::MissingBalance {
        tracing::warn!(position = position.id, token = %position.token_address, expected = position.size_tokens, first_read = onchain_tokens, "reconcile: borderline MissingBalance; confirming with a second read before closing");
        tokio::time::sleep(RECON_RECONFIRM_DELAY).await;
        let second = read_balance().await?;
        verdict = classify_recon(position.size_tokens, second, tol_frac);
        if verdict != ReconVerdict::MissingBalance {
            tracing::warn!(position = position.id, token = %position.token_address, expected = position.size_tokens, second_read = second, ?verdict, "reconcile: second read cleared the MissingBalance verdict; NOT closing");
        }
    }

    Ok(match verdict {
        ReconVerdict::Match => Reconciliation::Match,
        ReconVerdict::MissingBalance => Reconciliation::MissingBalance,
        ReconVerdict::UnexpectedBalance => Reconciliation::UnexpectedBalance,
    })
}

/// Boot recovery (Task 1.4): load every open position, reconcile it, and respawn
/// a watch task for it. Called once at startup, before the server accepts
/// requests, so a restart never strands an open position.
///
/// `wallet` is threaded through to every respawned manager unchanged (cloned
/// per position). As of Task 3.6, `main.rs` builds a real `(HotWallet,
/// NonceManager)` at boot whenever `HOT_WALLET_KEY` is configured and passes
/// it here — closing the gap Task 3.5 deliberately left open (a live position
/// recovered with `wallet: None` would panic on the
/// `.expect("live position without a wallet")` in `manager::do_sell`/the
/// confirm-add buy branch if it ever needed to place a live order). A process
/// with no hot wallet configured still passes `None` here, exactly as before
/// M3 — that remains correct fail-loud behavior for a live position recovered
/// in a paper-only deployment.
///
/// Live positions are also reconciled against their actual on-chain balance
/// before their manager is resumed — see [`reconcile`] and [`Reconciliation`].
/// A [`Reconciliation::MissingBalance`] verdict marks the position closed
/// instead of resuming a manager for it (there's nothing left to manage);
/// every other verdict (including a `reconcile` RPC error) resumes normally.
///
/// V4 live MissingBalance / UnexpectedBalance also disables new V4 entries
/// (`copy_allow_v4=false`) while exits remain available — clawback / custody
/// mismatch must not keep admitting fresh capital.
pub async fn recover_open_positions(
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &Arc<ControlState>,
    registry: &ManagerRegistry,
    wallet: Option<(wallet::HotWallet, executor::NonceManager)>,
) {
    let open = match store.open_positions().await {
        Ok(o) => o,
        Err(e) => {
            tracing::error!(?e, "failed to load open positions for crash recovery");
            return;
        }
    };
    if open.is_empty() {
        return;
    }
    tracing::info!(
        count = open.len(),
        "recovering open positions after restart"
    );
    for pos in open {
        let verdict = reconcile(cfg, store, &pos).await;
        match verdict {
            Ok(Reconciliation::NothingToReconcile) | Ok(Reconciliation::Match) => {
                manager::spawn_manager(
                    pos,
                    cfg.clone(),
                    store.clone(),
                    events.clone(),
                    Arc::clone(control),
                    registry.clone(),
                    wallet.clone(),
                );
            }
            Ok(Reconciliation::UnexpectedBalance) => {
                tracing::error!(position = pos.id, token = %pos.token_address, expected = pos.size_tokens, "RECONCILE ALERT: swapper holds more tokens than position record expects; resuming manager for a managed exit anyway");
                if v4_live_recon_should_halt(&pos, &Reconciliation::UnexpectedBalance) {
                    manager::disable_new_v4_entries(control, store, "v4_recon_unexpected_balance")
                        .await;
                }
                if v2_live_recon_should_halt(&pos, &Reconciliation::UnexpectedBalance) {
                    manager::disable_new_v2_entries(control, store, "v2_recon_unexpected_balance")
                        .await;
                }
                manager::spawn_manager(
                    pos,
                    cfg.clone(),
                    store.clone(),
                    events.clone(),
                    Arc::clone(control),
                    registry.clone(),
                    wallet.clone(),
                );
            }
            Ok(Reconciliation::MissingBalance) => {
                tracing::error!(position = pos.id, token = %pos.token_address, expected = pos.size_tokens, "RECONCILE ALERT: swapper holds far fewer tokens than position record expects; marking position closed-dirty, NOT resuming a manager (nothing left to manage)");
                if v4_live_recon_should_halt(&pos, &Reconciliation::MissingBalance) {
                    manager::disable_new_v4_entries(control, store, "v4_recon_missing_balance")
                        .await;
                }
                if v2_live_recon_should_halt(&pos, &Reconciliation::MissingBalance) {
                    manager::disable_new_v2_entries(control, store, "v2_recon_missing_balance")
                        .await;
                }
                log_unknown_clawback_fingerprint(cfg, &pos).await;
                let update = crate::types::PositionUpdate {
                    id: pos.id,
                    state: "closed".to_string(),
                    size_tokens: pos.size_tokens,
                    weth_out: pos.weth_out,
                    peak_price_weth: pos.peak_price_weth,
                    ladder_stage: pos.ladder_stage,
                    close_reason: Some("recon_missing_balance".to_string()),
                };
                if let Err(e) = store.update_position_state(&update).await {
                    tracing::error!(
                        position = pos.id,
                        ?e,
                        "failed to mark reconcile-missing position closed"
                    );
                }
            }
            Err(e) => {
                tracing::warn!(position = pos.id, ?e, "reconcile failed (e.g. transient RPC error); resuming watcher anyway rather than risk abandoning a healthy position");
                manager::spawn_manager(
                    pos,
                    cfg.clone(),
                    store.clone(),
                    events.clone(),
                    Arc::clone(control),
                    registry.clone(),
                    wallet.clone(),
                );
            }
        }
    }
}

/// Best-effort diagnostic for a `MissingBalance` verdict: fetches the
/// token's current runtime bytecode and logs its metadata-stripped SHA-256
/// fingerprint alongside whether the existing bytecode screen already knows
/// about it. Runs only on this rare failure path (not on every entry), so it
/// adds no RPC cost to normal operation while still letting us notice new
/// claw-back templates as they appear — see
/// docs/superpowers/specs/2026-07-14-clawback-bytecode-block-design.md.
///
/// Never fails the caller: an RPC error here is logged and swallowed, since
/// the position is already being marked closed regardless.
async fn log_unknown_clawback_fingerprint(cfg: &Config, position: &Position) {
    let Ok(token) = position.token_address.parse::<Address>() else {
        return;
    };
    let rpc = pick_rpc(cfg);
    match chain::get_code(&rpc, token).await {
        Ok(runtime) => {
            let fingerprint = crate::safety::bytecode::fingerprint_hex(&runtime);
            let already_known = matches!(
                crate::safety::bytecode::classify_bytecode(&runtime),
                crate::safety::bytecode::BytecodeVerdict::Dangerous(_)
            );
            tracing::warn!(
                position = position.id,
                token = %position.token_address,
                fingerprint = %fingerprint,
                already_known,
                "recon_missing_balance: recorded token fingerprint for claw-back template tracking"
            );
        }
        Err(e) => {
            tracing::warn!(position = position.id, token = %position.token_address, ?e, "recon_missing_balance: failed to fetch bytecode for claw-back fingerprint diagnostic (non-fatal)");
        }
    }
}

/// Result of a manual paper entry request.
#[derive(Debug)]
pub enum PaperEnterError {
    UnknownLaunch,
    BadAddress,
    DuplicateOpenPosition,
    SimFailed(String),
    NotSellable,
    Store(String),
    /// Fresh pre-buy re-check (`fresh_entry_check`): pool WETH liquidity has
    /// dropped below `min_liq_wei` since the original gate snapshot.
    LiquidityDried(u128),
    /// A2 (2026-07-26 copytrade-paper-to-live plan): re-check right at the
    /// point of persisting/spawning — the caller already checked
    /// `entries_allowed()` upstream, but that is a check-then-act race; an
    /// operator engaging the kill switch in the gap must still block this
    /// entry rather than let it land.
    Killed,
    /// A1 (2026-07-26 copytrade-paper-to-live plan): `control.mode()` asked
    /// for `confirm` or `auto`, but copytrade has no live/confirm entry path
    /// yet (Work Package B). Refusing loudly here — rather than silently
    /// opening a paper position — is the fix for the exact "operator flips
    /// mode to auto and it silently keeps paper trading" bug the plan opens
    /// with. The wrapped string is the mode that was requested.
    LiveNotSupported(&'static str),
    /// A5 (2026-07-26 copytrade-paper-to-live plan): the token's runtime
    /// bytecode matched a known claw-back template or a dangerous selector
    /// (`safety::bytecode::classify_bytecode`) — refused before a live buy
    /// would move real capital. The wrapped string is the classifier's
    /// reason (mirrors `safety::GateOutcome::Reject`'s reason string).
    ClawbackSuspected(String),
}

impl std::fmt::Display for PaperEnterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PaperEnterError::UnknownLaunch => write!(f, "no launch recorded for that token"),
            PaperEnterError::BadAddress => write!(f, "unparseable token/pool address"),
            PaperEnterError::DuplicateOpenPosition => {
                write!(f, "this leader already has an open position for that token")
            }
            PaperEnterError::SimFailed(e) => write!(f, "entry simulation failed: {e}"),
            PaperEnterError::NotSellable => write!(f, "token fails the honeypot sim at entry size"),
            PaperEnterError::Store(e) => write!(f, "store error: {e}"),
            PaperEnterError::LiquidityDried(w) => {
                write!(
                    f,
                    "pool liquidity dried up before entry could fire ({w} wei WETH)"
                )
            }
            PaperEnterError::Killed => {
                write!(f, "kill switch engaged; entries are not allowed")
            }
            PaperEnterError::LiveNotSupported(mode) => {
                write!(
                    f,
                    "control.mode() is '{mode}' but copytrade has no live/confirm entry path yet; refusing rather than silently paper-trading"
                )
            }
            PaperEnterError::ClawbackSuspected(reason) => {
                write!(
                    f,
                    "refused pre-buy: bytecode clawback check failed ({reason})"
                )
            }
        }
    }
}

/// Whether pool liquidity has fallen below the entry floor. Pure so the
/// threshold logic itself is unit-testable without an RPC (mirrors
/// `safety::liquidity::check_liquidity`'s identical comparison at gate
/// time — this is the same check, just re-run fresh).
fn liquidity_dried(pool_weth_wei: u128, min_liq_wei: u128) -> bool {
    pool_weth_wei < min_liq_wei
}

/// Fresh (zero-age) liquidity + honeypot re-check run immediately before a
/// LIVE entry spends real capital. The safety gate's own verdict can be
/// stale by the time an entry actually fires: the M4 scoring window checks
/// in at 30/30/60/180s after launch, and `confirm` mode adds an *unbounded*
/// human-approval delay on top of that — so a token that looked clean at
/// gate time can have its liquidity pulled, or turn out unsellable, before
/// we ever buy (docs/BUGS.md follow-up, 2026-07-13: positions #296/#298 both
/// failed on the *exit* side of exactly this staleness window). Reuses the
/// exact same `simulate_round_trip` honeypot check the gate and
/// `outcomes::evaluate_token` already run — see that module's identical
/// pattern — just re-run at the true moment capital is about to move,
/// rather than only at the gate's original decision.
async fn fresh_entry_check(
    cfg: &Config,
    rpc: &str,
    launch: &TokenLaunch,
) -> Result<(), PaperEnterError> {
    let pool: Address = launch
        .pool_address
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;
    let token: Address = launch
        .token_address
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;
    let weth: Address = crate::detector::WETH
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;

    let pool_weth_wei = chain::pool_weth_balance(rpc, weth, pool)
        .await
        .map_err(|e| {
            PaperEnterError::SimFailed(format!("pre-buy liquidity re-check failed: {e}"))
        })?;
    if liquidity_dried(pool_weth_wei, cfg.min_liq_wei) {
        return Err(PaperEnterError::LiquidityDried(pool_weth_wei));
    }

    let sim = simulate_round_trip(SimParams {
        rpc_url: rpc.to_string(),
        pool,
        token,
        weth,
        weth_is_token0: launch.weth_is_token0,
        weth_in_wei: cfg.scout_entry_wei,
    })
    .await
    .map_err(|e| PaperEnterError::SimFailed(format!("pre-buy sellability re-check failed: {e}")))?;
    if !sim.sell_ok || sim.haircut_bps == u64::MAX {
        return Err(PaperEnterError::NotSellable);
    }
    Ok(())
}

/// Open a paper position for `token_address` at `weth_in_wei` and spawn its
/// manager. Three callers: the manual burn-in hook (`POST /control/paper-enter`,
/// which passes no entry signal and `cfg.scout_entry_wei`), the M4 entry engine
/// (which passes the `entry_score` / `entry_funding_sources` captured at the
/// decision point — see migration `0007` — plus `entry_mc_weth`, migration
/// `0013` — and also `cfg.scout_entry_wei`), and the copytrade `copy_enter`
/// wrapper (2026-07-23 pivot), which passes a per-leader `weth_in_wei` instead
/// of the scout size — see the plan's "What is NEW" §4 note that `copy_enter`
/// "requires extending the enter signature". Returns the new position id.
#[allow(clippy::too_many_arguments)]
pub async fn paper_enter(
    token_address: &str,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &Arc<ControlState>,
    registry: &ManagerRegistry,
    weth_in_wei: u128,
    entry_score: Option<i32>,
    entry_funding_sources: Option<i32>,
    entry_mc_weth: Option<f64>,
) -> Result<i64, PaperEnterError> {
    let launch = match store.get_launch(token_address).await {
        Ok(Some(l)) => l,
        Ok(None) => return Err(PaperEnterError::UnknownLaunch),
        Err(e) => return Err(PaperEnterError::Store(e.to_string())),
    };
    let (pool, token, weth) = match (
        launch.pool_address.parse::<Address>(),
        token_address.parse::<Address>(),
        crate::detector::WETH.parse::<Address>(),
    ) {
        (Ok(p), Ok(t), Ok(w)) => (p, t, w),
        _ => return Err(PaperEnterError::BadAddress),
    };
    let rpc = pick_rpc(cfg);

    let fill =
        paper::simulate_paper_buy(&rpc, pool, token, weth, launch.weth_is_token0, weth_in_wei)
            .await
            .map_err(|e| PaperEnterError::SimFailed(e.to_string()))?;
    paper_enter_with_fill(
        token_address,
        cfg,
        store,
        events,
        control,
        registry,
        fill,
        entry_score,
        entry_funding_sources,
        entry_mc_weth,
        None,
    )
    .await
}

/// The leader address plus its exit-policy snapshot for a copytrade entry —
/// see `paper_enter_with_fill`'s `entry_leader` param.
#[derive(Debug, Clone, Copy)]
pub struct EntryLeader<'a> {
    pub address: &'a str,
    pub exit_policy: &'a str,
    pub personal_tp_mult: Option<f64>,
    pub personal_tp_pct: Option<i32>,
    /// Per-leader time-decay ceiling (migration `0020`). `None` = use the
    /// global `Config::max_hold_secs`.
    pub max_hold_secs: Option<i32>,
    /// Per-leader stop-loss opt-out snapshot (migration `0036`). Default
    /// callers that omit a leader should pass `true`.
    pub stop_loss_enabled: bool,
    /// Other cluster wallet for `cluster_hold` bags (migration `0045`).
    /// `None` for every solo / non-cluster entry.
    pub cluster_peer_wallet: Option<&'a str>,
}

/// Persist and start a paper position from a fill that has already passed the
/// required round-trip simulation. Copytrade uses this to avoid simulating the
/// same leader-sized fill once for its gate and again for entry.
/// `entry_leader` also carries the exit policy to snapshot onto the new
/// position (`None` for every non-copytrade caller, which always gets the
/// default `"ladder"` policy) — see migration `0016`'s doc comment.
#[allow(clippy::too_many_arguments)]
pub async fn paper_enter_with_fill(
    token_address: &str,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &Arc<ControlState>,
    registry: &ManagerRegistry,
    fill: paper::Fill,
    entry_score: Option<i32>,
    entry_funding_sources: Option<i32>,
    entry_mc_weth: Option<f64>,
    entry_leader: Option<EntryLeader<'_>>,
) -> Result<i64, PaperEnterError> {
    if !fill.ok || fill.tokens <= 0.0 {
        return Err(PaperEnterError::NotSellable);
    }
    let exit_policy = entry_leader
        .as_ref()
        .map(|l| l.exit_policy)
        .unwrap_or("ladder");
    let personal_tp_mult = entry_leader.as_ref().and_then(|l| l.personal_tp_mult);
    let personal_tp_pct = entry_leader.as_ref().and_then(|l| l.personal_tp_pct);
    let max_hold_secs = entry_leader.as_ref().and_then(|l| l.max_hold_secs);
    let stop_loss_enabled = entry_leader
        .as_ref()
        .map(|l| l.stop_loss_enabled)
        .unwrap_or(true);
    let cluster_peer_wallet = entry_leader.as_ref().and_then(|l| l.cluster_peer_wallet);
    let id = match entry_leader {
        Some(leader) => store
            .open_copytrade_position(
                token_address,
                leader.address,
                fill.price_weth_per_token,
                fill.tokens,
                fill.weth,
                entry_mc_weth,
                exit_policy,
                personal_tp_mult,
                personal_tp_pct,
                // Only V3 has an execution adapter today (see `venues`
                // module doc comment) — every position this function opens
                // necessarily entered on V3, so this is a fact, not a
                // placeholder. Revisit once a second venue can execute.
                "v3",
                max_hold_secs,
                stop_loss_enabled,
                "paper",
                cluster_peer_wallet,
            )
            .await
            .map_err(|e| PaperEnterError::Store(e.to_string()))?
            .ok_or(PaperEnterError::DuplicateOpenPosition)?,
        None => store
            .open_position(
                token_address,
                "paper",
                fill.price_weth_per_token,
                fill.tokens,
                fill.weth,
                entry_score,
                entry_funding_sources,
                entry_mc_weth,
            )
            .await
            .map_err(|e| PaperEnterError::Store(e.to_string()))?,
    };

    // Record the entry order (best-effort; the position is already durable).
    let order = NewOrder {
        position_id: id,
        side: "buy".into(),
        mode: "paper".into(),
        tx_hash: None,
        status: "filled".into(),
        weth_amount: Some(fill.weth),
        token_amount: Some(fill.tokens),
        fill_price_weth: Some(fill.price_weth_per_token),
        slippage_bps_used: Some(fill.haircut_bps.min(i64::MAX as u64) as i64),
        error: None,
        gas_weth: None,
    };
    if let Err(e) = store.record_order(&order).await {
        tracing::warn!(position = id, ?e, "failed to record entry order");
    }

    broadcast_event(
        events,
        &PositionEvent::PositionOpened {
            position_id: id,
            token_address: token_address.to_string(),
            mode: "paper".into(),
            entry_price_weth: fill.price_weth_per_token,
            size_tokens: fill.tokens,
            size_weth_in: fill.weth,
        },
    );

    let pos = Position {
        id,
        token_address: token_address.to_string(),
        mode: "paper".into(),
        state: "open".into(),
        entry_price_weth: fill.price_weth_per_token,
        size_tokens: fill.tokens,
        size_weth_in: fill.weth,
        weth_out: 0.0,
        peak_price_weth: Some(fill.price_weth_per_token),
        ladder_stage: 0,
        close_reason: None,
        opened_at_unix: now_secs() as i64,
        exit_policy: exit_policy.to_string(),
        personal_tp_mult,
        personal_tp_pct,
        route_venue: "v3".to_string(),
        max_hold_secs,
        stop_loss_enabled,
        fresh_capital_weth: fill.weth,
        pool_id: None,
        route_plan_json: None,
    };
    manager::spawn_manager(
        pos,
        cfg.clone(),
        store.clone(),
        events.clone(),
        Arc::clone(control),
        registry.clone(),
        None,
    );

    tracing::info!(position = id, token = %token_address, size_weth = fill.weth, "paper position opened (manual entry)");
    Ok(id)
}

/// Open a LIVE position for `token_address` at `weth_in_wei`, executing
/// a real on-chain buy via the executor, and spawn its manager with the wallet
/// handle attached. Mirrors `paper_enter` exactly except for the fill source
/// and `mode`. Callers: the manual `/control/live-enter` route (Task 3.6,
/// passing `cfg.scout_entry_wei`), `server::approve_entry` (confirm-mode
/// approval, M5, same), `pipeline::run`'s auto-entry branch (`auto` mode, M5,
/// same) when a wallet is configured, and — from copytrade's M3 (tiny-live
/// milestone) — a per-leader-sized `copy_enter` call, reusing this signature
/// "unchanged" exactly as the plan's M3 milestone note describes (the sizing
/// extension lands once, here, in M1, not again at M3).
/// Returns the new position id.
#[allow(clippy::too_many_arguments)]
pub async fn live_enter(
    token_address: &str,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &Arc<ControlState>,
    registry: &ManagerRegistry,
    hw: &wallet::HotWallet,
    nonce: &executor::NonceManager,
    weth_in_wei: u128,
    entry_score: Option<i32>,
    entry_funding_sources: Option<i32>,
    entry_mc_weth: Option<f64>,
) -> Result<i64, PaperEnterError> {
    let launch = match store.get_launch(token_address).await {
        Ok(Some(l)) => l,
        Ok(None) => return Err(PaperEnterError::UnknownLaunch),
        Err(e) => return Err(PaperEnterError::Store(e.to_string())),
    };
    let (pool, token) = match (
        launch.pool_address.parse::<Address>(),
        token_address.parse::<Address>(),
    ) {
        (Ok(p), Ok(t)) => (p, t),
        _ => return Err(PaperEnterError::BadAddress),
    };

    // Real capital is about to move — re-verify liquidity/sellability fresh
    // rather than trusting the gate's (possibly minutes-stale) verdict. See
    // `fresh_entry_check`'s doc comment for why this exists.
    fresh_entry_check(cfg, &hw.rpc_url, &launch).await?;

    let fill = executor::execute_buy(
        cfg,
        hw,
        nonce,
        pool,
        token,
        launch.weth_is_token0,
        weth_in_wei,
    )
    .await
    .map_err(|e| PaperEnterError::SimFailed(e.to_string()))?;
    if !fill.ok || fill.tokens <= 0.0 {
        return Err(PaperEnterError::NotSellable);
    }

    let id = store
        .open_position(
            token_address,
            "live",
            fill.price_weth_per_token,
            fill.tokens,
            fill.weth,
            entry_score,
            entry_funding_sources,
            entry_mc_weth,
        )
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?;

    // Record the entry order (best-effort; the position is already durable).
    let order = NewOrder {
        position_id: id,
        side: "buy".into(),
        mode: "live".into(),
        tx_hash: fill.tx_hash.clone(),
        status: "filled".into(),
        weth_amount: Some(fill.weth),
        token_amount: Some(fill.tokens),
        fill_price_weth: Some(fill.price_weth_per_token),
        slippage_bps_used: Some(fill.haircut_bps.min(i64::MAX as u64) as i64),
        error: None,
        gas_weth: fill.gas_weth,
    };
    if let Err(e) = store.record_order(&order).await {
        tracing::warn!(position = id, ?e, "failed to record live entry order");
    }

    broadcast_event(
        events,
        &PositionEvent::PositionOpened {
            position_id: id,
            token_address: token_address.to_string(),
            mode: "live".into(),
            entry_price_weth: fill.price_weth_per_token,
            size_tokens: fill.tokens,
            size_weth_in: fill.weth,
        },
    );

    let pos = Position {
        id,
        token_address: token_address.to_string(),
        mode: "live".into(),
        state: "open".into(),
        entry_price_weth: fill.price_weth_per_token,
        size_tokens: fill.tokens,
        size_weth_in: fill.weth,
        weth_out: 0.0,
        peak_price_weth: Some(fill.price_weth_per_token),
        ladder_stage: 0,
        close_reason: None,
        opened_at_unix: now_secs() as i64,
        exit_policy: "ladder".to_string(),
        personal_tp_mult: None,
        personal_tp_pct: None,
        route_venue: "v3".to_string(),
        max_hold_secs: None,
        stop_loss_enabled: true,
        fresh_capital_weth: fill.weth,
        pool_id: None,
        route_plan_json: None,
    };
    manager::spawn_manager(
        pos,
        cfg.clone(),
        store.clone(),
        events.clone(),
        Arc::clone(control),
        registry.clone(),
        Some((hw.clone(), nonce.clone())),
    );

    tracing::info!(position = id, token = %token_address, size_weth = fill.weth, "LIVE position opened");
    Ok(id)
}

/// B1 (2026-07-26 copytrade-paper-to-live plan): open a LIVE copytrade
/// position. Deliberately not a call into [`live_enter`] — that function
/// loads its `TokenLaunch` from the `launches` table via `store.get_launch`,
/// which copytrade tokens do not reliably have (they're discovered via
/// leader receipts, not the `PoolCreated` scanner). Takes the pool address
/// and token ordering the caller already resolved (`copytrade::resolve`'s
/// `TokenLaunch`) instead, so no `launches` row is required.
///
/// Also deliberately does **not** call [`fresh_entry_check`]: that runs a
/// full fork-sim round trip, and the caller (`copytrade::watcher`) already
/// ran the equivalent check (`paper::simulate_paper_buy`) moments ago to
/// reach this call at all — re-running it would roughly double entry
/// latency (A6) for the same answer. The one pre-buy check that sim
/// genuinely cannot speak to is added here instead (A5): a clawback
/// bytecode fingerprint check, gated on `Config::copy_safety_gate` (default
/// on). `chain::get_code` is a single RPC round trip on the order of tens
/// of milliseconds — cheap against the ~600ms entry budget, and a candidate
/// for running concurrently with the watcher's sim in a later pass (A5's
/// doc note) rather than here, sequentially, in this first cut.
/// Returns `(position_id, ws_to_tx_sent_ms)` — the latter is A6's live-send
/// timing, measured from `arrival_ms` (the caller's WS-arrival timestamp) to
/// the instant `executor::execute_buy` returns (sign + broadcast + receipt
/// wait) — the cost of going live, isolated from the sim time both paper
/// and live entries share.
#[allow(clippy::too_many_arguments)]
pub async fn copy_live_enter(
    token_address: &str,
    pool_address: &str,
    weth_is_token0: bool,
    entry_leader: EntryLeader<'_>,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &Arc<ControlState>,
    registry: &ManagerRegistry,
    hw: &wallet::HotWallet,
    nonce: &executor::NonceManager,
    weth_in_wei: u128,
    entry_mc_weth: Option<f64>,
    arrival_ms: i64,
) -> Result<(i64, i64), PaperEnterError> {
    let (pool, token) = match (
        pool_address.parse::<Address>(),
        token_address.parse::<Address>(),
    ) {
        (Ok(p), Ok(t)) => (p, t),
        _ => return Err(PaperEnterError::BadAddress),
    };

    if cfg.copy_safety_gate {
        let runtime = chain::get_code(&hw.rpc_url, token)
            .await
            .map_err(|e| PaperEnterError::SimFailed(format!("bytecode fetch failed: {e}")))?;
        if let BytecodeVerdict::Dangerous(reason) = classify_bytecode(&runtime) {
            tracing::error!(token = %token_address, leader = entry_leader.address, reason = %reason, "LIVE copytrade buy refused: bytecode clawback check failed");
            return Err(PaperEnterError::ClawbackSuspected(reason));
        }
    }

    let fill = executor::execute_buy(cfg, hw, nonce, pool, token, weth_is_token0, weth_in_wei)
        .await
        .map_err(|e| PaperEnterError::SimFailed(e.to_string()))?;
    // A6: captured right here — the earliest point at which the tx is both
    // sent and receipt-confirmed — rather than after the DB writes/manager
    // spawn below, so this number reflects only the live send's cost, not
    // this function's own bookkeeping.
    let ws_to_tx_sent_ms = now_unix_ms().saturating_sub(arrival_ms);
    if !fill.ok || fill.tokens <= 0.0 {
        return Err(PaperEnterError::NotSellable);
    }

    let id = store
        .open_copytrade_position(
            token_address,
            entry_leader.address,
            fill.price_weth_per_token,
            fill.tokens,
            fill.weth,
            entry_mc_weth,
            entry_leader.exit_policy,
            entry_leader.personal_tp_mult,
            entry_leader.personal_tp_pct,
            "v3",
            entry_leader.max_hold_secs,
            entry_leader.stop_loss_enabled,
            "live",
            entry_leader.cluster_peer_wallet,
        )
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?
        .ok_or(PaperEnterError::DuplicateOpenPosition)?;

    // Record the entry order (best-effort; the position is already durable).
    let order = NewOrder {
        position_id: id,
        side: "buy".into(),
        mode: "live".into(),
        tx_hash: fill.tx_hash.clone(),
        status: "filled".into(),
        weth_amount: Some(fill.weth),
        token_amount: Some(fill.tokens),
        fill_price_weth: Some(fill.price_weth_per_token),
        slippage_bps_used: Some(fill.haircut_bps.min(i64::MAX as u64) as i64),
        error: None,
        gas_weth: fill.gas_weth,
    };
    if let Err(e) = store.record_order(&order).await {
        tracing::warn!(
            position = id,
            ?e,
            "failed to record live copytrade entry order"
        );
    }

    broadcast_event(
        events,
        &PositionEvent::PositionOpened {
            position_id: id,
            token_address: token_address.to_string(),
            mode: "live".into(),
            entry_price_weth: fill.price_weth_per_token,
            size_tokens: fill.tokens,
            size_weth_in: fill.weth,
        },
    );

    let pos = Position {
        id,
        token_address: token_address.to_string(),
        mode: "live".into(),
        state: "open".into(),
        entry_price_weth: fill.price_weth_per_token,
        size_tokens: fill.tokens,
        size_weth_in: fill.weth,
        weth_out: 0.0,
        peak_price_weth: Some(fill.price_weth_per_token),
        ladder_stage: 0,
        close_reason: None,
        opened_at_unix: now_secs() as i64,
        exit_policy: entry_leader.exit_policy.to_string(),
        personal_tp_mult: entry_leader.personal_tp_mult,
        personal_tp_pct: entry_leader.personal_tp_pct,
        route_venue: "v3".to_string(),
        max_hold_secs: entry_leader.max_hold_secs,
        stop_loss_enabled: entry_leader.stop_loss_enabled,
        fresh_capital_weth: fill.weth,
        pool_id: None,
        route_plan_json: None,
    };
    manager::spawn_manager(
        pos,
        cfg.clone(),
        store.clone(),
        events.clone(),
        Arc::clone(control),
        registry.clone(),
        Some((hw.clone(), nonce.clone())),
    );

    tracing::info!(position = id, token = %token_address, leader = entry_leader.address, size_weth = fill.weth, ws_to_tx_sent_ms, "LIVE copytrade position opened");
    Ok((id, ws_to_tx_sent_ms))
}

fn ensure_v4_live_entries_allowed(control: &ControlState) -> Result<(), PaperEnterError> {
    if !control.entries_allowed() {
        return Err(PaperEnterError::Killed);
    }
    // Halt / operator toggle: durable `copy_allow_v4=false` must block capital
    // paths (auto enter + confirm-approve), not only observe-side authorization.
    if !control.copy_allow_v4() {
        return Err(PaperEnterError::SimFailed("v4_disabled".into()));
    }
    Ok(())
}

/// Whether a recover-time recon anomaly on this position should halt new V4
/// entries. Live V4 only — paper V4 / V3 leave `copy_allow_v4` alone.
pub(crate) fn v4_live_recon_should_halt(pos: &Position, recon: &Reconciliation) -> bool {
    live_recon_should_halt(pos, recon, "v4")
}

/// V2 twin of [`v4_live_recon_should_halt`], gating `copy_allow_v2`.
pub(crate) fn v2_live_recon_should_halt(pos: &Position, recon: &Reconciliation) -> bool {
    live_recon_should_halt(pos, recon, "v2")
}

fn live_recon_should_halt(pos: &Position, recon: &Reconciliation, venue: &str) -> bool {
    pos.route_venue == venue
        && manager::fill_source(&pos.mode) == manager::FillSource::Live
        && matches!(
            recon,
            Reconciliation::MissingBalance | Reconciliation::UnexpectedBalance
        )
}

fn ensure_v4_no_duplicate_open(has_open: bool) -> Result<(), PaperEnterError> {
    if has_open {
        return Err(PaperEnterError::DuplicateOpenPosition);
    }
    Ok(())
}

fn ensure_v4_native_float_covers(available: U256, required: U256) -> Result<(), PaperEnterError> {
    if available < required {
        return Err(PaperEnterError::SimFailed(format!(
            "v4_insufficient_native_float: required={required} available={available}"
        )));
    }
    Ok(())
}

/// Pure pre-send route checks for live V4 entry — same invariants as
/// [`route::decode_v4_route_plan`], plus an explicit all-V4 hop requirement.
fn validate_v4_live_entry_route(
    token_address: &str,
    route: &RoutePlanRecord,
) -> Result<(), PaperEnterError> {
    let token: Address = token_address
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;
    if route.schema_version != ROUTE_PLAN_SCHEMA_VERSION {
        return Err(PaperEnterError::SimFailed(format!(
            "unsupported route plan schema {}",
            route.schema_version
        )));
    }
    route
        .plan
        .verify()
        .map_err(|e| PaperEnterError::SimFailed(format!("route plan failed verification: {e}")))?;
    if route.plan.plan_hash() != route.plan_hash {
        return Err(PaperEnterError::SimFailed(
            "stored route plan hash mismatch".into(),
        ));
    }
    if route.plan.hop_count() != 1 {
        return Err(PaperEnterError::SimFailed(
            "live V4 supports exactly one hop".into(),
        ));
    }
    if route.plan.hops().iter().any(|h| h.venue != HopVenue::V4) {
        return Err(PaperEnterError::SimFailed(
            "live V4 entry requires a V4 venue route".into(),
        ));
    }
    if !route.plan.input_currency().is_zero() {
        return Err(PaperEnterError::SimFailed(
            "live V4 requires native ETH input".into(),
        ));
    }
    if route.plan.output_token() != token {
        return Err(PaperEnterError::SimFailed(
            "stored route output does not match position token".into(),
        ));
    }
    Ok(())
}

/// Whether a copytrade confirm pending should take the V4 approve path.
/// True when the linked leader trade carries a V4 venue / route plan, or when
/// the parked `pool_address` is a V4 id / synthetic `v4:{hash}` (so we refuse
/// loudly instead of silently calling V3 `copy_live_enter`).
pub fn copy_pending_is_v4(
    pool_address: &str,
    linked: Option<&crate::store::PendingCopyRouteContext>,
) -> bool {
    if let Some(t) = linked {
        if t.venue.as_deref() == Some("v4") || t.route_plan_json.is_some() {
            return true;
        }
    }
    let trimmed = pool_address.trim();
    trimmed.starts_with("v4:") || (trimmed.starts_with("0x") && trimmed.len() == 66)
}

/// Deserialize + verify a carried V4 `RoutePlanRecord` for confirm approval.
/// Missing or invalid plans fail loudly — never invent a V3 pool path.
pub fn verified_v4_route_for_approve(
    token_address: &str,
    route_plan_json: Option<&serde_json::Value>,
) -> Result<RoutePlanRecord, PaperEnterError> {
    let value = route_plan_json.ok_or_else(|| {
        PaperEnterError::SimFailed(
            "v4_route_plan_required: confirm approval missing route_plan_json on linked leader trade"
                .into(),
        )
    })?;
    let record: RoutePlanRecord = serde_json::from_value(value.clone()).map_err(|e| {
        PaperEnterError::SimFailed(format!(
            "invalid V4 route_plan_json on linked leader trade: {e}"
        ))
    })?;
    validate_v4_live_entry_route(token_address, &record)?;
    Ok(record)
}

/// Authorize a confirm-mode V4 gate fill via a cold
/// [`paper::simulate_paper_buy_v4`] round-trip + [`paper::buy_fill_is_actionable`].
///
/// Warm Plan-2 `plan_sim_*` columns on the linked leader trade are **shadow
/// telemetry only** — they must never authorize live size / min_out. The
/// propose-time cold gate is re-run here so approve shares the same single
/// authorization boundary as auto EnterLive.
pub async fn authorize_v4_approve_fill(
    cfg: &Config,
    token_address: &str,
    route: &RoutePlanRecord,
    linked: &crate::store::PendingCopyRouteContext,
    size_weth: f64,
) -> Result<paper::Fill, PaperEnterError> {
    // Structural lock: warm plan_sim_* must never short-circuit this path.
    debug_assert_eq!(
        v4_approve_fill_source(linked),
        V4ApproveFillSource::ColdResim
    );
    let hop = route.plan.hops().first().ok_or_else(|| {
        PaperEnterError::SimFailed("v4 route plan has no hops for approve re-sim".into())
    })?;
    let key = hop.implied_pool_key().ok_or_else(|| {
        PaperEnterError::SimFailed(
            "v4 route hop missing PoolKey fields; cannot re-sim for approve".into(),
        )
    })?;
    let pool_manager = parse_pool_manager(cfg).ok_or_else(|| {
        PaperEnterError::SimFailed(
            "V4_POOL_MANAGER not set / invalid; cannot re-sim for approve".into(),
        )
    })?;
    let token: Address = token_address
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;
    let amount_in_wei = crate::copytrade::weth_to_wei(size_weth);
    let rpc = pick_rpc(cfg);
    let fill = paper::simulate_paper_buy_v4(&rpc, pool_manager, &key, token, amount_in_wei)
        .await
        .map_err(|e| PaperEnterError::SimFailed(format!("v4 approve cold re-sim failed: {e}")))?;
    if !fill.ok {
        return Err(PaperEnterError::NotSellable);
    }
    Ok(fill)
}

/// Approve always cold-re-sims — warm `plan_sim_*` is never a live source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V4ApproveFillSource {
    ColdResim,
}

/// Pure decision for which fill source approve uses. Always
/// [`V4ApproveFillSource::ColdResim`], even when warm `plan_sim_*` fields are
/// complete and actionable.
pub fn v4_approve_fill_source(
    _linked: &crate::store::PendingCopyRouteContext,
) -> V4ApproveFillSource {
    V4ApproveFillSource::ColdResim
}


fn ensure_v2_live_entries_allowed(control: &ControlState) -> Result<(), PaperEnterError> {
    if !control.entries_allowed() {
        return Err(PaperEnterError::Killed);
    }
    if !control.copy_allow_v2() {
        return Err(PaperEnterError::SimFailed("v2_disabled".into()));
    }
    Ok(())
}

fn ensure_v2_no_duplicate_open(has_open: bool) -> Result<(), PaperEnterError> {
    if has_open {
        return Err(PaperEnterError::DuplicateOpenPosition);
    }
    Ok(())
}

fn ensure_v2_weth_float_covers(available: U256, required: U256) -> Result<(), PaperEnterError> {
    if available < required {
        return Err(PaperEnterError::SimFailed(format!(
            "v2_insufficient_weth_float: required={required} available={available}"
        )));
    }
    Ok(())
}

fn validate_v2_live_entry_route(
    pool_address: &str,
    weth_is_token0: Option<bool>,
) -> Result<(Address, bool), PaperEnterError> {
    let pool: Address = pool_address
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;
    let w0 = weth_is_token0.ok_or_else(|| {
        PaperEnterError::SimFailed("v2 route missing weth_is_token0".into())
    })?;
    Ok((pool, w0))
}

/// Live V2 copytrade entry: pre-trade sim gate already passed in the watcher.
/// Sends via [`executor::execute_v2_buy`], persists the receipt fill, starts
/// the manager. No paper fallback.
#[allow(clippy::too_many_arguments)]
pub async fn copy_v2_live_enter(
    token_address: &str,
    pool_address: &str,
    weth_is_token0: bool,
    fee_bps: u64,
    entry_leader: EntryLeader<'_>,
    gate_fill: &paper::Fill,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &Arc<ControlState>,
    registry: &ManagerRegistry,
    hw: &wallet::HotWallet,
    nonce: &executor::NonceManager,
    arrival_ms: i64,
) -> Result<(i64, i64), PaperEnterError> {
    ensure_v2_live_entries_allowed(control)?;
    let (pool, _) = validate_v2_live_entry_route(pool_address, Some(weth_is_token0))?;

    let token: Address = token_address
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;

    let has_open = store
        .has_open_position_for_leader_token(token_address, entry_leader.address)
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?;
    ensure_v2_no_duplicate_open(has_open)?;

    if cfg.copy_safety_gate {
        let runtime = chain::get_code(&hw.rpc_url, token)
            .await
            .map_err(|e| PaperEnterError::SimFailed(format!("bytecode fetch failed: {e}")))?;
        if let BytecodeVerdict::Dangerous(reason) = classify_bytecode(&runtime) {
            tracing::error!(token = %token_address, leader = entry_leader.address, reason = %reason, "LIVE V2 copytrade buy refused: bytecode clawback check failed");
            return Err(PaperEnterError::ClawbackSuspected(reason));
        }
    }

    let weth_in_wei = (gate_fill.weth.max(0.0) * 1e18) as u128;

    let swapper: Address = {
        let trimmed = cfg.swapper_v2_address.trim();
        if trimmed.is_empty() {
            return Err(PaperEnterError::SimFailed(
                "SWAPPER_V2_ADDRESS not set / invalid".into(),
            ));
        }
        trimmed.parse().map_err(|_| {
            PaperEnterError::SimFailed("SWAPPER_V2_ADDRESS not set / invalid".into())
        })?
    };
    let weth: Address = crate::detector::WETH
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;
    let provider = chain::http_provider(&hw.rpc_url)
        .map_err(|e| PaperEnterError::SimFailed(format!("v2 float provider: {e}")))?;
    let erc = chain::IERC20::new(weth, &provider);
    let available = erc
        .balanceOf(swapper)
        .call()
        .await
        .map_err(|e| PaperEnterError::SimFailed(format!("v2 float check failed: {e}")))?
        ._0;
    ensure_v2_weth_float_covers(available, U256::from(weth_in_wei))?;

    // Ensure venue_registry has a V2 row with weth_is_token0 so manager can resolve.
    let mut route = crate::venues::RouteDescriptor::v2(
        format!("{pool:#x}"),
        Some(weth_is_token0),
        crate::venues::ResolveSource::Receipt,
    );
    if fee_bps != 0 && fee_bps != crate::execution::route::DEFAULT_V2_FEE_BPS {
        route.fee_tier = Some(fee_bps as u32);
    }
    store
        .upsert_venue_registry(token_address, &route)
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?;

    ensure_v2_live_entries_allowed(control)?;

    let fill = executor::execute_v2_buy(
        cfg,
        hw,
        nonce,
        pool,
        token,
        weth_is_token0,
        fee_bps,
        weth_in_wei,
    )
    .await
    .map_err(|e| PaperEnterError::SimFailed(e.to_string()))?;
    let ws_to_tx_sent_ms = now_unix_ms().saturating_sub(arrival_ms);
    if !fill.ok || fill.tokens <= 0.0 {
        return Err(PaperEnterError::NotSellable);
    }

    let id = store
        .open_copytrade_position(
            token_address,
            entry_leader.address,
            fill.price_weth_per_token,
            fill.tokens,
            fill.weth,
            None,
            entry_leader.exit_policy,
            entry_leader.personal_tp_mult,
            entry_leader.personal_tp_pct,
            "v2",
            entry_leader.max_hold_secs,
            entry_leader.stop_loss_enabled,
            "live",
            entry_leader.cluster_peer_wallet,
        )
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?
        .ok_or(PaperEnterError::DuplicateOpenPosition)?;

    let order = NewOrder {
        position_id: id,
        side: "buy".into(),
        mode: "live".into(),
        tx_hash: fill.tx_hash.clone(),
        status: "filled".into(),
        weth_amount: Some(fill.weth),
        token_amount: Some(fill.tokens),
        fill_price_weth: Some(fill.price_weth_per_token),
        slippage_bps_used: Some(fill.haircut_bps.min(i64::MAX as u64) as i64),
        error: None,
        gas_weth: fill.gas_weth,
    };
    if let Err(e) = store.record_order(&order).await {
        tracing::warn!(
            position = id,
            ?e,
            "failed to record live V2 copytrade entry order"
        );
    }

    broadcast_event(
        events,
        &PositionEvent::PositionOpened {
            position_id: id,
            token_address: token_address.to_string(),
            mode: "live".into(),
            entry_price_weth: fill.price_weth_per_token,
            size_tokens: fill.tokens,
            size_weth_in: fill.weth,
        },
    );

    let pos = Position {
        id,
        token_address: token_address.to_string(),
        mode: "live".into(),
        state: "open".into(),
        entry_price_weth: fill.price_weth_per_token,
        size_tokens: fill.tokens,
        size_weth_in: fill.weth,
        weth_out: 0.0,
        peak_price_weth: Some(fill.price_weth_per_token),
        ladder_stage: 0,
        close_reason: None,
        opened_at_unix: now_secs() as i64,
        exit_policy: entry_leader.exit_policy.to_string(),
        personal_tp_mult: entry_leader.personal_tp_mult,
        personal_tp_pct: entry_leader.personal_tp_pct,
        route_venue: "v2".to_string(),
        max_hold_secs: entry_leader.max_hold_secs,
        stop_loss_enabled: entry_leader.stop_loss_enabled,
        fresh_capital_weth: fill.weth,
        pool_id: None,
        route_plan_json: None,
    };
    manager::spawn_manager(
        pos,
        cfg.clone(),
        store.clone(),
        events.clone(),
        Arc::clone(control),
        registry.clone(),
        Some((hw.clone(), nonce.clone())),
    );

    tracing::info!(position = id, token = %token_address, leader = entry_leader.address, size_weth = fill.weth, ws_to_tx_sent_ms, "LIVE V2 copytrade position opened");
    Ok((id, ws_to_tx_sent_ms))
}

/// Live V4 copytrade entry: consumes one cold-gate fill + verified route,
/// sends via [`executor::execute_v4_buy`], persists the **receipt** fill
/// (never `gate_fill`), and starts the shared manager with the wallet.
/// No paper fallback on any failure.
#[allow(clippy::too_many_arguments)]
pub async fn copy_v4_live_enter(
    token_address: &str,
    entry_leader: EntryLeader<'_>,
    route: &RoutePlanRecord,
    gate_fill: &paper::Fill,
    cfg: &Config,
    store: &Store,
    events: &broadcast::Sender<String>,
    control: &Arc<ControlState>,
    registry: &ManagerRegistry,
    hw: &wallet::HotWallet,
    nonce: &executor::NonceManager,
    arrival_ms: i64,
) -> Result<(i64, i64), PaperEnterError> {
    ensure_v4_live_entries_allowed(control)?;
    validate_v4_live_entry_route(token_address, route)?;

    let token: Address = token_address
        .parse()
        .map_err(|_| PaperEnterError::BadAddress)?;

    let has_open = store
        .has_open_position_for_leader_token(token_address, entry_leader.address)
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?;
    ensure_v4_no_duplicate_open(has_open)?;

    if cfg.copy_safety_gate {
        let runtime = chain::get_code(&hw.rpc_url, token)
            .await
            .map_err(|e| PaperEnterError::SimFailed(format!("bytecode fetch failed: {e}")))?;
        if let BytecodeVerdict::Dangerous(reason) = classify_bytecode(&runtime) {
            tracing::error!(token = %token_address, leader = entry_leader.address, reason = %reason, "LIVE V4 copytrade buy refused: bytecode clawback check failed");
            return Err(PaperEnterError::ClawbackSuspected(reason));
        }
    }

    let native_in_wei = (gate_fill.weth.max(0.0) * 1e18) as u128;
    let expected_tokens_wei = (gate_fill.tokens.max(0.0) * 1e18) as u128;

    // Pre-send float refusal (same check execute_v4_buy will re-run before nonce).
    let swapper: Address = {
        let trimmed = cfg.swapper_v4_address.trim();
        if trimmed.is_empty() {
            return Err(PaperEnterError::SimFailed(
                "SWAPPER_V4_ADDRESS not set / invalid".into(),
            ));
        }
        trimmed.parse().map_err(|_| {
            PaperEnterError::SimFailed("SWAPPER_V4_ADDRESS not set / invalid".into())
        })?
    };
    let available =
        executor::require_v4_native_float(&hw.rpc_url, swapper, U256::from(native_in_wei))
            .await
            .map_err(|e| {
                let msg = e.to_string();
                if msg.contains("v4_insufficient_native_float") {
                    PaperEnterError::SimFailed(msg)
                } else {
                    PaperEnterError::SimFailed(format!("v4 float check failed: {msg}"))
                }
            })?;
    ensure_v4_native_float_covers(available, U256::from(native_in_wei))?;

    // Re-check kill immediately before capital moves (check-then-act race).
    ensure_v4_live_entries_allowed(control)?;

    let fill = executor::execute_v4_buy(
        cfg,
        hw,
        nonce,
        &route.plan,
        native_in_wei,
        expected_tokens_wei,
    )
    .await
    .map_err(|e| PaperEnterError::SimFailed(e.to_string()))?;
    let ws_to_tx_sent_ms = now_unix_ms().saturating_sub(arrival_ms);
    if !fill.ok || fill.tokens <= 0.0 {
        return Err(PaperEnterError::NotSellable);
    }

    let id = store
        .open_v4_copytrade_position(
            token_address,
            entry_leader.address,
            &fill,
            None,
            entry_leader.exit_policy,
            entry_leader.personal_tp_mult,
            entry_leader.personal_tp_pct,
            entry_leader.max_hold_secs,
            entry_leader.stop_loss_enabled,
            route,
            entry_leader.cluster_peer_wallet,
        )
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?
        .ok_or(PaperEnterError::DuplicateOpenPosition)?;

    let order = NewOrder {
        position_id: id,
        side: "buy".into(),
        mode: "live".into(),
        tx_hash: fill.tx_hash.clone(),
        status: "filled".into(),
        weth_amount: Some(fill.weth),
        token_amount: Some(fill.tokens),
        fill_price_weth: Some(fill.price_weth_per_token),
        slippage_bps_used: Some(fill.haircut_bps.min(i64::MAX as u64) as i64),
        error: None,
        gas_weth: fill.gas_weth,
    };
    if let Err(e) = store.record_order(&order).await {
        tracing::warn!(
            position = id,
            ?e,
            "failed to record live V4 copytrade entry order"
        );
    }

    broadcast_event(
        events,
        &PositionEvent::PositionOpened {
            position_id: id,
            token_address: token_address.to_string(),
            mode: "live".into(),
            entry_price_weth: fill.price_weth_per_token,
            size_tokens: fill.tokens,
            size_weth_in: fill.weth,
        },
    );

    let route_plan_json = serde_json::to_value(route).ok();
    let pool_id = route
        .plan
        .hops()
        .iter()
        .find_map(|h| h.pool_id.map(|id| format!("{id:#x}")));
    let pos = Position {
        id,
        token_address: token_address.to_string(),
        mode: "live".into(),
        state: "open".into(),
        entry_price_weth: fill.price_weth_per_token,
        size_tokens: fill.tokens,
        size_weth_in: fill.weth,
        weth_out: 0.0,
        peak_price_weth: Some(fill.price_weth_per_token),
        ladder_stage: 0,
        close_reason: None,
        opened_at_unix: now_secs() as i64,
        exit_policy: entry_leader.exit_policy.to_string(),
        personal_tp_mult: entry_leader.personal_tp_mult,
        personal_tp_pct: entry_leader.personal_tp_pct,
        route_venue: "v4".to_string(),
        max_hold_secs: entry_leader.max_hold_secs,
        stop_loss_enabled: entry_leader.stop_loss_enabled,
        fresh_capital_weth: fill.weth,
        pool_id,
        route_plan_json,
    };
    manager::spawn_manager(
        pos,
        cfg.clone(),
        store.clone(),
        events.clone(),
        Arc::clone(control),
        registry.clone(),
        Some((hw.clone(), nonce.clone())),
    );

    tracing::info!(position = id, token = %token_address, leader = entry_leader.address, size_weth = fill.weth, ws_to_tx_sent_ms, "LIVE V4 copytrade position opened");
    Ok((id, ws_to_tx_sent_ms))
}

/// Confirm mode (Task 4.4): park a qualifying signal instead of auto-entering.
/// `size_weth` is informational only — see migration `0009`'s doc comment for
/// why the actual fill size at approval time is decided live, not by this
/// value. Returns the new `pending_entries` id.
pub async fn propose_entry(
    token_address: &str,
    store: &Store,
    events: &broadcast::Sender<String>,
    score: Option<i32>,
    funding_sources: Option<i32>,
    mc_weth: Option<f64>,
    size_weth: f64,
) -> Result<i64, PaperEnterError> {
    let id = store
        .insert_pending_entry(token_address, score, funding_sources, mc_weth, size_weth)
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?;
    broadcast_event(
        events,
        &PositionEvent::EntryProposed {
            pending_id: id,
            token_address: token_address.to_string(),
            score,
            funding_sources,
            size_weth,
            leader: None,
        },
    );
    tracing::info!(pending_id = id, token = %token_address, score, funding_sources, "entry proposed (confirm mode)");
    Ok(id)
}

/// B2 (2026-07-26 copytrade-paper-to-live plan): the copytrade analogue of
/// [`propose_entry`] — parks a leader buy as a `pending_entries` row for a
/// human decision instead of entering (paper or live) directly, carrying
/// the `pool_address`/`weth_is_token0`/`leader` a later `copy_live_enter`
/// call (at approval time, see `server::approve_entry`) needs, since
/// copytrade has no `launches` row to re-derive them from the way the
/// scanner path does.
#[allow(clippy::too_many_arguments)]
pub async fn propose_copy_entry(
    token_address: &str,
    pool_address: &str,
    weth_is_token0: bool,
    leader_address: &str,
    store: &Store,
    events: &broadcast::Sender<String>,
    entry_mc_weth: Option<f64>,
    size_weth: f64,
) -> Result<i64, PaperEnterError> {
    let id = store
        .insert_pending_copy_entry(
            token_address,
            leader_address,
            pool_address,
            weth_is_token0,
            entry_mc_weth,
            size_weth,
        )
        .await
        .map_err(|e| PaperEnterError::Store(e.to_string()))?;
    broadcast_event(
        events,
        &PositionEvent::EntryProposed {
            pending_id: id,
            token_address: token_address.to_string(),
            score: None,
            funding_sources: None,
            size_weth,
            leader: Some(leader_address.to_string()),
        },
    );
    tracing::info!(pending_id = id, token = %token_address, leader = leader_address, "copytrade entry proposed (confirm mode)");
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ExecMode;
    use crate::detector::WETH;
    use crate::venues::route_plan::{HopVenue, PlanHop, RoutePlan, RoutePlanRecord, NATIVE};
    use crate::venues::PoolKey;
    use alloy::primitives::{Address as AlloyAddress, B256, U256};

    // Default production tolerance (5%), as a fraction.
    const TOL: f64 = 0.05;

    const SWAPPER_V3: &str = "0x1111111111111111111111111111111111111111";
    const SWAPPER_V4: &str = "0x2222222222222222222222222222222222222222";
    const CARCAT: &str = "0xf12d7850fdfacb3aef433b96a76774a62353cccc";
    const REFERENCE_POOL_ID: &str =
        "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03";
    const HOOK: &str = "0x31200554eca1eff6d130dbec7975afa1234b60cc";
    const POOL_MANAGER: &str = "0x8366a39cc670b4001a1121b8f6a443a643e40951";

    fn recon_test_cfg() -> Config {
        let vars = [
            ("DATABASE_URL", "postgres://x"),
            ("ALCHEMY_WS", ""),
            ("ALCHEMY_RPC", ""),
            ("SEQUENCER_FEED_WS", ""),
            ("PUBLIC_RPC", ""),
            ("SERVER_BIND", "127.0.0.1:8080"),
            ("V4_POOL_MANAGER", POOL_MANAGER),
            ("SWAPPER_ADDRESS", SWAPPER_V3),
            ("SWAPPER_V4_ADDRESS", SWAPPER_V4),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()));
        envy::from_iter(vars).expect("envy should deserialize with required fields")
    }

    fn sample_v4_record() -> RoutePlanRecord {
        let key = PoolKey {
            currency0: "0x0000000000000000000000000000000000000000".to_string(),
            currency1: CARCAT.to_string(),
            fee: 0,
            tick_spacing: 200,
            hooks: HOOK.to_string(),
        };
        let pool_id: B256 = REFERENCE_POOL_ID.parse().unwrap();
        let hop = PlanHop::v4(NATIVE, CARCAT.parse::<Address>().unwrap(), &key, pool_id)
            .expect("reference hop");
        let plan = RoutePlan::new(vec![hop]).expect("single-hop plan");
        RoutePlanRecord::new(plan, 20250727, B256::repeat_byte(0xab), Some(1_000))
    }

    #[test]
    fn reconcile_custody_v3_reads_swapper_address() {
        let cfg = recon_test_cfg();
        let route = route::PositionRoute::V3 {
            pool: Address::repeat_byte(0x33),
            token: Address::repeat_byte(0x44),
            weth: WETH.parse().unwrap(),
            weth_is_token0: true,
        };
        let custody = route.custody_address(&cfg).unwrap();
        assert_eq!(custody, SWAPPER_V3.parse::<Address>().unwrap());
        assert_ne!(custody, SWAPPER_V4.parse::<Address>().unwrap());
    }

    #[test]
    fn reconcile_custody_v4_reads_swapper_v4_address() {
        let cfg = recon_test_cfg();
        let route = route::PositionRoute::V4 {
            pool_manager: POOL_MANAGER.parse().unwrap(),
            token: CARCAT.parse().unwrap(),
            record: sample_v4_record(),
        };
        let custody = route.custody_address(&cfg).unwrap();
        assert_eq!(custody, SWAPPER_V4.parse::<Address>().unwrap());
        assert_ne!(custody, SWAPPER_V3.parse::<Address>().unwrap());
    }

    #[tokio::test]
    async fn malformed_v4_route_is_reconcile_error_not_v3_custody() {
        // Missing route_plan_json must fail route resolution — reconcile must
        // not silently fall back to reading SWAPPER_ADDRESS (V3).
        let url = match std::env::var("TEST_DATABASE_URL") {
            Ok(u) => u,
            Err(_) => {
                eprintln!("skipping: TEST_DATABASE_URL not set");
                return;
            }
        };
        let store = Store::connect(&url).await.expect("connect radar_test");
        let cfg = recon_test_cfg();
        let pos = Position {
            id: 99,
            token_address: CARCAT.to_string(),
            mode: "live".into(),
            state: "open".into(),
            entry_price_weth: 1e-9,
            size_tokens: 100.0,
            size_weth_in: 0.01,
            weth_out: 0.0,
            peak_price_weth: Some(1e-9),
            ladder_stage: 0,
            close_reason: None,
            opened_at_unix: 0,
            exit_policy: "ladder".into(),
            personal_tp_mult: None,
            personal_tp_pct: None,
            route_venue: "v4".into(),
            max_hold_secs: None,
            stop_loss_enabled: true,
            fresh_capital_weth: 0.01,
            pool_id: Some(REFERENCE_POOL_ID.to_string()),
            route_plan_json: None,
        };
        let err = route::PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect_err("missing V4 route_plan_json must be an explicit error");
        assert!(
            err.to_string().contains("route_plan_json"),
            "error should name missing JSON, not fall back to V3: {err}"
        );
        // Reconcile itself must surface the same failure rather than reading
        // V3 custody — no silent reinterpretation as SWAPPER_ADDRESS.
        let recon_err = reconcile(&cfg, &store, &pos)
            .await
            .expect_err("reconcile must error on malformed V4 route");
        assert!(
            recon_err.to_string().contains("route")
                || recon_err.to_string().contains("route_plan_json"),
            "reconcile error should name the route failure: {recon_err}"
        );
    }

    #[test]
    fn classify_reconciliation_pure() {
        // Position expects tokens; wallet holds ~the same => Match.
        assert_eq!(classify_recon(1000.0, 1000.0, TOL), ReconVerdict::Match);
        // Wallet holds far fewer (sold/rugged out from under us) => Missing.
        assert_eq!(
            classify_recon(1000.0, 0.0, TOL),
            ReconVerdict::MissingBalance
        );
        // Wallet holds tokens for a position we think is closed => Unknown handled by caller.
        assert_eq!(
            classify_recon(0.0, 1000.0, TOL),
            ReconVerdict::UnexpectedBalance
        );
    }

    #[test]
    fn fee_on_transfer_gap_is_a_match_not_a_fabricated_loss() {
        // docs/BUGS.md #3: a ~1.05% tax gap flipped the old flat-1% tolerance
        // to MissingBalance and force-closed a healthy position at a 100% loss.
        // 2,058,376.32 expected vs 2,036,672.18 on-chain (98.95% held).
        assert_eq!(
            classify_recon(2_058_376.32, 2_036_672.18, TOL),
            ReconVerdict::Match
        );
    }

    #[test]
    fn a_real_missing_balance_still_trips_under_the_wider_tolerance() {
        // 5% tolerance still catches genuinely-gone custody (here, 50% held).
        assert_eq!(
            classify_recon(2_000_000.0, 1_000_000.0, TOL),
            ReconVerdict::MissingBalance
        );
    }

    #[test]
    fn liquidity_dried_pure() {
        // Pool still comfortably above the floor => healthy.
        assert!(!liquidity_dried(
            1_000_000_000_000_000_000,
            250_000_000_000_000_000
        ));
        // Exactly at the floor => not yet dried (matches
        // `safety::liquidity::check_liquidity`'s strict-less-than comparison).
        assert!(!liquidity_dried(
            250_000_000_000_000_000,
            250_000_000_000_000_000
        ));
        // Below the floor (liquidity pulled since the gate's snapshot) => dried.
        assert!(liquidity_dried(
            1_000_000_000_000_000,
            250_000_000_000_000_000
        ));
    }

    #[test]
    fn manager_registry_isolates_same_token_positions_by_id() {
        let registry = ManagerRegistry::new();
        let (tx_a, mut rx_a) = mpsc::channel(1);
        let (tx_b, mut rx_b) = mpsc::channel(1);
        registry.register(10, tx_a);
        registry.register(20, tx_b);

        assert!(registry.try_send(10, ManagerCommand::LeaderSell { pct: 100 }));
        assert!(matches!(
            rx_a.try_recv(),
            Ok(ManagerCommand::LeaderSell { pct: 100 })
        ));
        assert!(rx_b.try_recv().is_err());

        registry.unregister(10);
        assert!(!registry.try_send(10, ManagerCommand::LeaderSell { pct: 100 }));
        assert!(registry.try_send(20, ManagerCommand::LeaderSell { pct: 100 }));
    }

    #[test]
    fn copy_v2_live_enter_rejects_killed_control() {
        let control = ControlState::new(ExecMode::Auto, true);
        control.set_copy_allow_v2_for_test(true);
        assert!(matches!(
            ensure_v2_live_entries_allowed(&control),
            Err(PaperEnterError::Killed)
        ));
        let live = ControlState::new(ExecMode::Auto, false);
        live.set_copy_allow_v2_for_test(true);
        assert!(ensure_v2_live_entries_allowed(&live).is_ok());
    }

    #[test]
    fn copy_v2_live_enter_rejects_copy_allow_v2_disabled() {
        let control = ControlState::new(ExecMode::Auto, false);
        assert!(!control.copy_allow_v2());
        let err = ensure_v2_live_entries_allowed(&control).unwrap_err();
        assert!(
            matches!(&err, PaperEnterError::SimFailed(msg) if msg.contains("v2_disabled")),
            "disabled V2 must refuse live enter: {err}"
        );
        control.set_copy_allow_v2_for_test(true);
        assert!(ensure_v2_live_entries_allowed(&control).is_ok());
    }

    #[test]
    fn copy_v2_live_enter_rejects_insufficient_weth_float() {
        let err = ensure_v2_weth_float_covers(U256::from(1u64), U256::from(2u64)).unwrap_err();
        assert!(
            matches!(err, PaperEnterError::SimFailed(ref s) if s.contains("v2_insufficient_weth_float")),
            "insufficient float must be refused: {err}"
        );
        assert!(ensure_v2_weth_float_covers(U256::from(2u64), U256::from(2u64)).is_ok());
    }

    #[test]
    fn copy_v2_live_enter_rejects_missing_weth_is_token0() {
        let err = validate_v2_live_entry_route("0x1111111111111111111111111111111111111111", None)
            .unwrap_err();
        assert!(
            err.to_string().contains("weth_is_token0"),
            "missing orientation must be refused: {err}"
        );
        assert!(validate_v2_live_entry_route(
            "0x1111111111111111111111111111111111111111",
            Some(true)
        )
        .is_ok());
    }

    #[test]
    fn copy_v2_live_enter_rejects_duplicate_leader_token_position() {
        assert!(matches!(
            ensure_v2_no_duplicate_open(true),
            Err(PaperEnterError::DuplicateOpenPosition)
        ));
        assert!(ensure_v2_no_duplicate_open(false).is_ok());
    }

    #[test]
    fn copy_v4_live_enter_rejects_killed_control() {
        let control = ControlState::new(ExecMode::Auto, true);
        control.set_copy_allow_v4_for_test(true);
        assert!(matches!(
            ensure_v4_live_entries_allowed(&control),
            Err(PaperEnterError::Killed)
        ));
        let live = ControlState::new(ExecMode::Auto, false);
        live.set_copy_allow_v4_for_test(true);
        assert!(ensure_v4_live_entries_allowed(&live).is_ok());
    }

    #[test]
    fn copy_v4_live_enter_rejects_copy_allow_v4_disabled() {
        // Halt / operator toggle must bind the capital path, not only observe.
        let control = ControlState::new(ExecMode::Auto, false);
        assert!(
            !control.copy_allow_v4(),
            "ControlState::new defaults copy_allow_v4=false"
        );
        let err = ensure_v4_live_entries_allowed(&control).unwrap_err();
        assert!(
            matches!(&err, PaperEnterError::SimFailed(msg) if msg.contains("v4_disabled")),
            "disabled V4 must refuse live enter: {err}"
        );
        control.set_copy_allow_v4_for_test(true);
        assert!(ensure_v4_live_entries_allowed(&control).is_ok());
    }

    #[test]
    fn copy_v4_live_enter_rejects_non_v4_route() {
        let weth: AlloyAddress = WETH.parse().unwrap();
        let token: AlloyAddress = CARCAT.parse().unwrap();
        let hop = PlanHop::v3(weth, token, AlloyAddress::repeat_byte(0x55));
        let plan = RoutePlan::new(vec![hop]).expect("v3 plan");
        let record = RoutePlanRecord::new(plan, 20250727, B256::ZERO, Some(1));
        let err = validate_v4_live_entry_route(CARCAT, &record).unwrap_err();
        assert!(
            matches!(
                err,
                PaperEnterError::BadAddress | PaperEnterError::SimFailed(_)
            ),
            "non-V4 route must be refused: {err}"
        );
        assert!(
            err.to_string().contains("v4")
                || err.to_string().contains("V4")
                || err.to_string().contains("venue"),
            "error should name V4/venue: {err}"
        );
    }

    #[test]
    fn copy_v4_live_enter_rejects_multi_hop_route() {
        let mid = AlloyAddress::repeat_byte(0x77);
        let token: AlloyAddress = CARCAT.parse().unwrap();
        let hop0 = PlanHop::v3(NATIVE, mid, AlloyAddress::repeat_byte(0x55));
        let key = PoolKey {
            currency0: format!("{mid:#x}"),
            currency1: CARCAT.to_string(),
            fee: 0,
            tick_spacing: 200,
            hooks: HOOK.to_string(),
        };
        let pool_id = key.derive_pool_id().expect("pool id");
        let hop1 = PlanHop::v4(mid, token, &key, pool_id).expect("v4 hop");
        let plan = RoutePlan::new(vec![hop0, hop1]).expect("multi-hop");
        let record = RoutePlanRecord::new(plan, 20250727, B256::ZERO, Some(1));
        let err = validate_v4_live_entry_route(CARCAT, &record).unwrap_err();
        assert!(
            err.to_string().contains("hop") || err.to_string().contains("one"),
            "multi-hop must be refused: {err}"
        );
    }

    #[test]
    fn copy_v4_live_enter_rejects_weth_non_native_input() {
        let weth: AlloyAddress = WETH.parse().unwrap();
        let token: AlloyAddress = CARCAT.parse().unwrap();
        // Sort currencies the way V4 does (lower address = currency0).
        let (c0, c1) = if weth < token {
            (format!("{weth:#x}"), format!("{token:#x}"))
        } else {
            (format!("{token:#x}"), format!("{weth:#x}"))
        };
        let key = PoolKey {
            currency0: c0,
            currency1: c1,
            fee: 0,
            tick_spacing: 200,
            hooks: HOOK.to_string(),
        };
        let pool_id = key.derive_pool_id().expect("pool id");
        let hop = PlanHop::v4(weth, token, &key, pool_id).expect("weth hop");
        assert_eq!(hop.venue, HopVenue::V4);
        let plan = RoutePlan::new(vec![hop]).expect("single hop");
        plan.verify()
            .expect("weth-input plan must verify so we isolate the native-input gate");
        let record = RoutePlanRecord::new(plan, 20250727, B256::ZERO, Some(1));
        let err = validate_v4_live_entry_route(CARCAT, &record).unwrap_err();
        assert!(
            err.to_string().contains("native") || err.to_string().contains("ETH"),
            "WETH/non-native input must be refused: {err}"
        );
    }

    #[test]
    fn copy_v4_live_enter_rejects_output_token_mismatch() {
        let other = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let err = validate_v4_live_entry_route(other, &sample_v4_record()).unwrap_err();
        assert!(
            err.to_string().contains("output") || err.to_string().contains("token"),
            "output mismatch must be refused: {err}"
        );
    }

    #[test]
    fn copy_v4_live_enter_rejects_invalid_plan_hash() {
        let mut record = sample_v4_record();
        record.plan_hash = B256::repeat_byte(0xff);
        let err = validate_v4_live_entry_route(CARCAT, &record).unwrap_err();
        assert!(
            err.to_string().contains("hash"),
            "invalid plan hash must be refused: {err}"
        );
    }

    #[test]
    fn copy_v4_live_enter_rejects_insufficient_native_float() {
        let err = ensure_v4_native_float_covers(U256::from(1u64), U256::from(2u64)).unwrap_err();
        assert!(
            matches!(err, PaperEnterError::SimFailed(ref s) if s.contains("v4_insufficient_native_float")),
            "insufficient float must be refused: {err}"
        );
        assert!(ensure_v4_native_float_covers(U256::from(2u64), U256::from(2u64)).is_ok());
    }

    #[test]
    fn copy_v4_live_enter_rejects_duplicate_leader_token_position() {
        // Store-level proof: `has_open_position_for_leader_token` → this guard.
        // Task 8 also covers the enter path; Task 10 must not re-assert Display.
        assert!(matches!(
            ensure_v4_no_duplicate_open(true),
            Err(PaperEnterError::DuplicateOpenPosition)
        ));
        assert!(ensure_v4_no_duplicate_open(false).is_ok());
    }

    #[test]
    fn copy_v4_live_enter_accepts_verified_native_single_hop() {
        assert!(validate_v4_live_entry_route(CARCAT, &sample_v4_record()).is_ok());
    }

    #[test]
    fn copy_pending_is_v4_detects_venue_plan_and_pool_shape() {
        let mut linked = crate::store::PendingCopyRouteContext {
            venue: Some("v4".into()),
            route_plan_json: None,
            our_size_weth: None,
            plan_sim_buy_ok: None,
            plan_sim_sell_ok: None,
            plan_sim_tokens_out: None,
            plan_sim_haircut_bps: None,
        };
        assert!(copy_pending_is_v4(
            "0x1111111111111111111111111111111111111111",
            Some(&linked)
        ));
        linked.venue = Some("v3".into());
        linked.route_plan_json = Some(serde_json::json!({}));
        assert!(copy_pending_is_v4(
            "0x1111111111111111111111111111111111111111",
            Some(&linked)
        ));
        assert!(copy_pending_is_v4(
            "v4:0xabababababababababababababababababababababababababababababababab",
            None
        ));
        assert!(copy_pending_is_v4(
            "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03",
            None
        ));
        assert!(!copy_pending_is_v4(
            "0x1111111111111111111111111111111111111111",
            None
        ));
        linked.venue = Some("v3".into());
        linked.route_plan_json = None;
        assert!(!copy_pending_is_v4(
            "0x1111111111111111111111111111111111111111",
            Some(&linked)
        ));
    }

    #[test]
    fn verified_v4_route_for_approve_refuses_missing_or_invalid() {
        let err = verified_v4_route_for_approve(CARCAT, None).expect_err("missing plan");
        assert!(err.to_string().contains("v4_route_plan_required"));

        let bad = serde_json::json!({"not": "a plan"});
        let err = verified_v4_route_for_approve(CARCAT, Some(&bad)).expect_err("invalid plan");
        assert!(err.to_string().contains("invalid V4 route_plan_json"));

        let good = serde_json::to_value(sample_v4_record()).unwrap();
        assert!(verified_v4_route_for_approve(CARCAT, Some(&good)).is_ok());
    }

    #[test]
    fn warm_plan_sim_fields_are_not_live_authorization() {
        // Regression lock for Important #4: even complete warm plan_sim_*
        // must not authorize — approve always cold-re-sims.
        let warm_only = crate::store::PendingCopyRouteContext {
            venue: Some("v4".into()),
            route_plan_json: None,
            our_size_weth: Some(0.02),
            plan_sim_buy_ok: Some(true),
            plan_sim_sell_ok: Some(true),
            plan_sim_tokens_out: Some((0.5e18 as u128).to_string()),
            plan_sim_haircut_bps: Some(100),
        };
        assert_eq!(
            v4_approve_fill_source(&warm_only),
            V4ApproveFillSource::ColdResim
        );
        let empty = crate::store::PendingCopyRouteContext {
            venue: Some("v4".into()),
            route_plan_json: None,
            our_size_weth: None,
            plan_sim_buy_ok: None,
            plan_sim_sell_ok: None,
            plan_sim_tokens_out: None,
            plan_sim_haircut_bps: None,
        };
        assert_eq!(
            v4_approve_fill_source(&empty),
            V4ApproveFillSource::ColdResim
        );
    }

    #[test]
    fn v4_live_recon_anomaly_should_halt_new_entries() {
        let live_v4 = Position {
            id: 1,
            token_address: CARCAT.into(),
            mode: "live".into(),
            state: "open".into(),
            entry_price_weth: 0.001,
            size_tokens: 1000.0,
            size_weth_in: 0.02,
            weth_out: 0.0,
            peak_price_weth: None,
            ladder_stage: 0,
            close_reason: None,
            opened_at_unix: 0,
            exit_policy: "ladder".into(),
            personal_tp_mult: None,
            personal_tp_pct: None,
            route_venue: "v4".into(),
            max_hold_secs: None,
            stop_loss_enabled: true,
            fresh_capital_weth: 0.02,
            pool_id: Some("0xabc".into()),
            route_plan_json: None,
        };
        assert!(v4_live_recon_should_halt(
            &live_v4,
            &Reconciliation::MissingBalance
        ));
        assert!(v4_live_recon_should_halt(
            &live_v4,
            &Reconciliation::UnexpectedBalance
        ));
        assert!(!v4_live_recon_should_halt(&live_v4, &Reconciliation::Match));

        let mut paper_v4 = live_v4.clone();
        paper_v4.mode = "paper".into();
        assert!(!v4_live_recon_should_halt(
            &paper_v4,
            &Reconciliation::MissingBalance
        ));

        let mut live_v3 = live_v4.clone();
        live_v3.route_venue = "v3".into();
        assert!(!v4_live_recon_should_halt(
            &live_v3,
            &Reconciliation::MissingBalance
        ));

        // A live V2 anomaly halts V2, not V4, and vice versa — the two durable
        // toggles must stay independent.
        let mut live_v2 = live_v4.clone();
        live_v2.route_venue = "v2".into();
        assert!(v2_live_recon_should_halt(
            &live_v2,
            &Reconciliation::MissingBalance
        ));
        assert!(v2_live_recon_should_halt(
            &live_v2,
            &Reconciliation::UnexpectedBalance
        ));
        assert!(!v2_live_recon_should_halt(&live_v2, &Reconciliation::Match));
        assert!(!v4_live_recon_should_halt(
            &live_v2,
            &Reconciliation::MissingBalance
        ));
        assert!(!v2_live_recon_should_halt(
            &live_v4,
            &Reconciliation::MissingBalance
        ));

        let mut paper_v2 = live_v2.clone();
        paper_v2.mode = "paper".into();
        assert!(!v2_live_recon_should_halt(
            &paper_v2,
            &Reconciliation::MissingBalance
        ));
    }

    #[test]
    fn launchpad_discovery_event_carries_everything_an_adapter_author_needs() {
        // The alert must be self-sufficient: nobody should have to re-derive
        // the surface from prod SQL to start writing the adapter.
        let event = PositionEvent::LaunchpadSurfaceDiscovered {
            family_hash: "0xfam".into(),
            tx_to: "0x32e8d5b0b8643dc002864a2f5e4481e59eb714cb".into(),
            selector: "0x06501a6a".into(),
            unlocker: Some("0x91d032555cb90a8b2792eeab5f192c41a6a647ef".into()),
            hooks: vec!["0xf295127365a2c3055fdfba01b0596da56dcfa444".into()],
            example_tx: "0x92461b2b".into(),
            gate_state: "confirmed".into(),
        };
        let json = serde_json::to_string(&event).expect("event must serialize for /ws");
        for needle in [
            "launchpad_surface_discovered",
            "0x06501a6a",
            "0x91d032555cb90a8b2792eeab5f192c41a6a647ef",
            "0x92461b2b",
        ] {
            assert!(
                json.contains(needle),
                "alert payload must contain {needle}: {json}"
            );
        }
    }
}
