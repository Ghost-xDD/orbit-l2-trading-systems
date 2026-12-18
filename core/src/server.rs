use crate::chain;
use crate::config::Config;
use crate::control::{validate_cluster_params, ControlState, ExecMode};
use crate::execution;
use crate::execution::wallet::read_eth_weth_balance;
use crate::execution::ManagerRegistry;
use crate::store::Store;
use crate::supervise::HealthProbe;
use alloy::primitives::Address;
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::State,
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::oneshot;

#[derive(Clone)]
pub struct AppState {
    pub events: broadcast::Sender<String>, // JSON-serialized domain events
    pub control: Arc<ControlState>,
    pub store: Store,
    pub cfg: Config,
    /// One probe per supervised background task; `/health` reports each one's
    /// staleness (see `supervise`).
    pub health: Arc<Vec<HealthProbe>>,
    /// Directory of running position managers (M4 Task 4.2); also needed here
    /// so manual/approved entries spawn their manager the same way the
    /// pipeline's auto-entry does — see `execution::paper_enter`.
    pub registry: ManagerRegistry,
    /// Live send path (M3), when `HOT_WALLET_KEY` is configured. `None` keeps
    /// the system paper-only — `/control/live-enter` rejects with a clear
    /// error rather than silently no-op'ing when this is `None`.
    pub wallet: Option<(
        execution::wallet::HotWallet,
        execution::executor::NonceManager,
    )>,
    /// Copytrade roster hot mirror (M4 admin `/control/leaders`) — loaded
    /// unconditionally in `main.rs` regardless of `STRATEGY`, see that
    /// loader's doc comment.
    pub roster: Arc<crate::copytrade::roster::RosterState>,
}

pub fn router(state: AppState) -> Router {
    // Every route that can read a balance or move money/state is gated behind
    // `require_admin_token`; `/health`, `/ws`, and `/chain/prices` stay open
    // (health checks must work with no credentials, and both are read-only
    // data already visible on the unauthenticated dashboard) — see
    // docs/superpowers/specs/2026-07-13-dashboard-telegram-admin-design.md.
    let admin = Router::new()
        .route("/control", get(get_control))
        .route("/control/mode", post(set_mode))
        .route("/control/kill", post(set_kill))
        .route("/control/copy-allow-v4", post(set_copy_allow_v4))
        .route("/control/copy-allow-v2", post(set_copy_allow_v2))
        .route(
            "/control/float-rebalance",
            post(set_float_rebalance_enabled),
        )
        .route("/control/copy-solo", post(set_copy_solo_enabled))
        .route("/control/copy-cluster", post(set_copy_cluster_enabled))
        .route("/control/copy-fast-path", post(set_copy_fast_path))
        .route(
            "/control/risk-limits",
            get(get_risk_limits).post(set_risk_limits),
        )
        .route(
            "/control/cluster-params",
            get(get_cluster_params).post(set_cluster_params),
        )
        .route("/control/paper-enter", post(paper_enter))
        .route("/control/live-enter", post(live_enter))
        .route("/control/pending", get(list_pending))
        .route("/control/approve", post(approve_entry))
        .route("/control/reject", post(reject_entry))
        .route("/control/force-close", post(force_close))
        .route("/control/leaders", get(list_leaders).post(upsert_leader))
        .route("/control/leaders/toggle", post(toggle_leader))
        .route("/control/leaders/history", get(leader_config_history))
        .route(
            "/control/leaders/:addr",
            axum::routing::delete(delete_leader),
        )
        .route("/control/leader-trades", get(list_leader_trades))
        .route("/cluster-events", get(get_cluster_events))
        .route("/wallet/balance", get(wallet_balance))
        .route("/wallet/transfer", post(wallet_transfer))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_admin_token,
        ));

    Router::new()
        .route("/ws", get(ws_handler))
        .route("/health", get(health))
        .route("/chain/prices", post(chain_prices))
        .merge(admin)
        .with_state(state)
}

// ---- Admin auth --------------------------------------------------------------

/// Axum middleware: every request must carry `Authorization: Bearer
/// <RADAR_ADMIN_TOKEN>` matching the configured token, or it's rejected with
/// `401` before reaching the handler. See [`token_authorized`] for the
/// (pure, unit-tested) comparison itself.
async fn require_admin_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let provided = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if !token_authorized(provided, &state.cfg.admin_token) {
        return (
            StatusCode::UNAUTHORIZED,
            "missing or invalid Authorization: Bearer <token>",
        )
            .into_response();
    }
    next.run(request).await
}

/// Pure authorization check, split out so the policy is unit-testable with no
/// axum/HTTP plumbing. `configured` empty means the operator hasn't set
/// `RADAR_ADMIN_TOKEN` yet — the control API stays open exactly as it always
/// has (fail-open on missing config, matching this project's existing
/// empty-string-means-disabled convention), NOT a silent bypass of a token
/// that IS configured. Once `configured` is non-empty, `provided` must be
/// present, well-formed (`Bearer <token>`), and match exactly.
fn token_authorized(provided: Option<&str>, configured: &str) -> bool {
    if configured.is_empty() {
        return true;
    }
    match provided.and_then(|h| h.strip_prefix("Bearer ")) {
        Some(token) => token == configured,
        None => false,
    }
}

#[cfg(test)]
mod auth_tests {
    use super::token_authorized;

    #[test]
    fn unset_token_allows_every_request() {
        assert!(token_authorized(None, ""));
        assert!(token_authorized(Some("Bearer whatever"), ""));
    }

    #[test]
    fn missing_header_is_rejected_once_a_token_is_configured() {
        assert!(!token_authorized(None, "secret"));
    }

    #[test]
    fn wrong_token_is_rejected() {
        assert!(!token_authorized(Some("Bearer nope"), "secret"));
    }

    #[test]
    fn malformed_header_without_bearer_prefix_is_rejected() {
        assert!(!token_authorized(Some("secret"), "secret"));
    }

    #[test]
    fn correct_bearer_token_is_authorized() {
        assert!(token_authorized(Some("Bearer secret"), "secret"));
    }
}

// ---- Health -----------------------------------------------------------------

#[derive(Serialize)]
struct TaskHealth {
    name: &'static str,
    healthy: bool,
    last_beat_secs: u64,
    threshold_secs: u64,
}

#[derive(Serialize)]
struct HealthReport {
    status: &'static str, // "ok" | "degraded"
    tasks: Vec<TaskHealth>,
}

/// Liveness-aware health: green only if every supervised task has beat within
/// its staleness threshold. Returns 503 when degraded so an external uptime
/// monitor (DEPLOYMENT.md) catches a "green but dead" process instead of
/// trusting a bare "ok".
async fn health(State(state): State<AppState>) -> Response {
    let tasks: Vec<TaskHealth> = state
        .health
        .iter()
        .map(|p| TaskHealth {
            name: p.name(),
            healthy: p.is_healthy(),
            last_beat_secs: p.last_beat_age().as_secs(),
            threshold_secs: p.threshold().as_secs(),
        })
        .collect();
    let all_healthy = tasks.iter().all(|t| t.healthy);
    let report = HealthReport {
        status: if all_healthy { "ok" } else { "degraded" },
        tasks,
    };
    let code = if all_healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(report)).into_response()
}

// ---- Control (master switch + kill switch) ----------------------------------

#[derive(Serialize)]
struct ControlView {
    mode: &'static str,
    killed: bool,
    copy_allow_v4: bool,
    copy_allow_v2: bool,
    float_rebalance_enabled: bool,
    copy_solo_enabled: bool,
    copy_cluster_enabled: bool,
    copy_fast_path: bool,
}

impl ControlView {
    fn from(control: &ControlState) -> Self {
        Self {
            mode: control.mode().as_str(),
            killed: control.is_killed(),
            copy_allow_v4: control.copy_allow_v4(),
            copy_allow_v2: control.copy_allow_v2(),
            float_rebalance_enabled: control.float_rebalance_enabled(),
            copy_solo_enabled: control.copy_solo_enabled(),
            copy_cluster_enabled: control.copy_cluster_enabled(),
            copy_fast_path: control.copy_fast_path(),
        }
    }
}

async fn get_control(State(state): State<AppState>) -> Json<ControlView> {
    Json(ControlView::from(&state.control))
}

#[derive(Deserialize)]
struct SetModeBody {
    mode: String,
}

async fn set_mode(State(state): State<AppState>, Json(body): Json<SetModeBody>) -> Response {
    let mode = match ExecMode::parse(&body.mode) {
        Ok(m) => m,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    match state.control.set_mode(&state.store, mode).await {
        Ok(()) => Json(ControlView::from(&state.control)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist mode change");
            (StatusCode::INTERNAL_SERVER_ERROR, "failed to persist mode").into_response()
        }
    }
}

#[derive(Deserialize)]
struct SetKillBody {
    killed: bool,
}

async fn set_kill(State(state): State<AppState>, Json(body): Json<SetKillBody>) -> Response {
    match state.control.set_killed(&state.store, body.killed).await {
        Ok(()) => Json(ControlView::from(&state.control)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist kill toggle");
            (StatusCode::INTERNAL_SERVER_ERROR, "failed to persist kill").into_response()
        }
    }
}

#[derive(Deserialize)]
struct SetCopyAllowV4Body {
    enabled: bool,
}

/// `POST /control/copy-allow-v4` — the admin-dashboard toggle for the V4
/// paper-sim path (2026-07-26 plan Phase 2, migration `0023`). Deliberately
/// as unguarded as `/control/mode`/`/control/kill` (same `/control/*`
/// bearer-token gate, see `docs/DEPLOYMENT.md`'s `RADAR_ADMIN_TOKEN` entry)
/// — this flag never sends a live transaction on its own; it only decides
/// whether an `Observed` V4 route also gets a real simulated fill/haircut
/// instead of the cheap Layer B mark (see `copytrade::watcher::simulate_v4_observed`).
async fn set_copy_allow_v4(
    State(state): State<AppState>,
    Json(body): Json<SetCopyAllowV4Body>,
) -> Response {
    match state
        .control
        .set_copy_allow_v4(&state.store, body.enabled)
        .await
    {
        Ok(()) => Json(ControlView::from(&state.control)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist copy_allow_v4 toggle");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist copy_allow_v4",
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct SetCopyAllowV2Body {
    enabled: bool,
}

/// `POST /control/copy-allow-v2` — admin-dashboard toggle for V2 live execution
/// (2026-07-30 V2 Live Executor, migration `0037`). Same bearer-token gate as
/// the other `/control/*` endpoints. Default off; flipping on requires a
/// deployed/funded `RadarSwapperV2`.
async fn set_copy_allow_v2(
    State(state): State<AppState>,
    Json(body): Json<SetCopyAllowV2Body>,
) -> Response {
    match state
        .control
        .set_copy_allow_v2(&state.store, body.enabled)
        .await
    {
        Ok(()) => Json(ControlView::from(&state.control)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist copy_allow_v2 toggle");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist copy_allow_v2",
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct SetFloatRebalanceEnabledBody {
    enabled: bool,
}

/// `POST /control/float-rebalance` — admin-dashboard toggle for the
/// Hot/V2/V3/V4 autorebalancer (2026-07-30 float autorebalancing, migration
/// `0038`). Same bearer-token gate as the other `/control/*` endpoints.
/// Default off; the periodic task and reactive trigger (see
/// `execution::rebalance`) are already wired regardless, so flipping this
/// is a pure runtime switch — no redeploy or wallet reconfiguration needed.
async fn set_float_rebalance_enabled(
    State(state): State<AppState>,
    Json(body): Json<SetFloatRebalanceEnabledBody>,
) -> Response {
    match state
        .control
        .set_float_rebalance_enabled(&state.store, body.enabled)
        .await
    {
        Ok(()) => Json(ControlView::from(&state.control)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist float_rebalance_enabled toggle");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist float_rebalance_enabled",
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct SetCopySoloEnabledBody {
    enabled: bool,
}

/// `POST /control/copy-solo` — admin-dashboard toggle for solo-copy live
/// entries (2026-07-31 cluster + fast-copy, migration `0040`). Default on;
/// flipping off gates the existing solo flow without touching cluster.
async fn set_copy_solo_enabled(
    State(state): State<AppState>,
    Json(body): Json<SetCopySoloEnabledBody>,
) -> Response {
    match state
        .control
        .set_copy_solo_enabled(&state.store, body.enabled)
        .await
    {
        Ok(()) => Json(ControlView::from(&state.control)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist copy_solo_enabled toggle");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist copy_solo_enabled",
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct SetCopyClusterEnabledBody {
    enabled: bool,
}

/// `POST /control/copy-cluster` — admin-dashboard toggle for cluster-mode
/// entries (2026-07-31 cluster + fast-copy, migration `0040`). Default off.
async fn set_copy_cluster_enabled(
    State(state): State<AppState>,
    Json(body): Json<SetCopyClusterEnabledBody>,
) -> Response {
    match state
        .control
        .set_copy_cluster_enabled(&state.store, body.enabled)
        .await
    {
        Ok(()) => Json(ControlView::from(&state.control)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist copy_cluster_enabled toggle");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist copy_cluster_enabled",
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct SetCopyFastPathBody {
    enabled: bool,
}

/// `POST /control/copy-fast-path` — admin-dashboard toggle for feed
/// decode-and-broadcast-before-receipt (2026-07-31 cluster + fast-copy,
/// migration `0040`). Default off.
async fn set_copy_fast_path(
    State(state): State<AppState>,
    Json(body): Json<SetCopyFastPathBody>,
) -> Response {
    match state
        .control
        .set_copy_fast_path(&state.store, body.enabled)
        .await
    {
        Ok(()) => Json(ControlView::from(&state.control)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist copy_fast_path toggle");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist copy_fast_path",
            )
                .into_response()
        }
    }
}

/// A7 (2026-07-26 copytrade-paper-to-live plan): current + default exposure
/// caps in one response, so the dashboard editor can show both side by side
/// and offer "reset to default" per field without a second request. `effective`
/// is exactly what `ExposureLimits::from_control` would compute right now
/// (override where set, `cfg` default otherwise); `defaults` is always the
/// boot-time `Config` value regardless of any override, so a reset target is
/// always known even after edits.
#[derive(Serialize)]
struct RiskLimitsView {
    effective: EffectiveLimits,
    defaults: EffectiveLimits,
    /// The raw per-field override — `null` fields are using the default.
    /// Lets the dashboard distinguish "set to the same value as the
    /// default" from "not overridden at all".
    overrides: crate::types::RiskLimitsOverride,
}

#[derive(Serialize)]
struct EffectiveLimits {
    max_concurrent_positions: u32,
    max_total_at_risk_weth: f64,
    per_token_max_weth: f64,
    daily_loss_breaker_weth: f64,
}

impl From<crate::execution::entry::ExposureLimits> for EffectiveLimits {
    fn from(l: crate::execution::entry::ExposureLimits) -> Self {
        EffectiveLimits {
            max_concurrent_positions: l.max_concurrent,
            max_total_at_risk_weth: l.max_total_at_risk_weth,
            per_token_max_weth: l.per_token_max_weth,
            daily_loss_breaker_weth: l.daily_loss_breaker_weth,
        }
    }
}

async fn get_risk_limits(State(state): State<AppState>) -> Json<RiskLimitsView> {
    Json(RiskLimitsView {
        effective: crate::execution::entry::ExposureLimits::from_control(
            &state.control,
            &state.cfg,
        )
        .into(),
        defaults: crate::execution::entry::ExposureLimits::from_cfg(&state.cfg).into(),
        overrides: state.control.risk_limits(),
    })
}

/// `POST /control/risk-limits` — body is a [`crate::types::RiskLimitsOverride`];
/// any field set to `null`/omitted resets that one field back to the
/// `Config` default (see the type's own doc comment) rather than requiring
/// an all-or-nothing reset. Validated the same way `upsert_leader` validates
/// `LeaderConfig`: positive values, per-token capped at the total, and a
/// sanity ceiling so a fat-fingered extra zero can't authorise a
/// wallet-emptying entry (A7's acceptance note).
async fn set_risk_limits(
    State(state): State<AppState>,
    Json(body): Json<crate::types::RiskLimitsOverride>,
) -> Response {
    if let Some(v) = body.max_concurrent_positions {
        if v == 0 || v > 100 {
            return (
                StatusCode::BAD_REQUEST,
                "max_concurrent_positions must be between 1 and 100",
            )
                .into_response();
        }
    }
    // 5 WETH ceiling: generous headroom over any plausible cap (today's live
    // defaults are two orders of magnitude smaller) while still catching a
    // fat-fingered extra zero before it becomes a wallet-emptying entry.
    const SANITY_CEILING_WETH: f64 = 5.0;
    for (name, v) in [
        ("max_total_at_risk_weth", body.max_total_at_risk_weth),
        ("per_token_max_weth", body.per_token_max_weth),
        ("daily_loss_breaker_weth", body.daily_loss_breaker_weth),
    ] {
        if let Some(v) = v {
            if !(v > 0.0 && v <= SANITY_CEILING_WETH) {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("{name} must be > 0 and <= {SANITY_CEILING_WETH} WETH"),
                )
                    .into_response();
            }
        }
    }
    // Cross-field check only when BOTH are being set explicitly in this same
    // request — comparing an explicit value against the other field's
    // resolved-default would silently reject a perfectly consistent partial
    // edit (e.g. only ever lowering the total, never touching per-token).
    if let (Some(total), Some(per_token)) = (body.max_total_at_risk_weth, body.per_token_max_weth) {
        if per_token > total {
            return (
                StatusCode::BAD_REQUEST,
                "per_token_max_weth must not exceed max_total_at_risk_weth",
            )
                .into_response();
        }
    }
    match state.control.set_risk_limits(&state.store, body).await {
        Ok(()) => get_risk_limits(State(state)).await.into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist risk limits");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist risk limits",
            )
                .into_response()
        }
    }
}

/// `GET /control/cluster-params` — current scout/confirm sizes, window, NEO min.
async fn get_cluster_params(
    State(state): State<AppState>,
) -> Json<crate::types::ClusterParams> {
    Json(state.control.cluster_params())
}

/// `POST /control/cluster-params` — body is a [`crate::types::ClusterParams`].
/// Validated against Global Constraints via [`validate_cluster_params`].
async fn set_cluster_params(
    State(state): State<AppState>,
    Json(body): Json<crate::types::ClusterParams>,
) -> Response {
    if let Err(msg) = validate_cluster_params(&body) {
        return (StatusCode::BAD_REQUEST, msg).into_response();
    }
    match state.control.set_cluster_params(&state.store, body).await {
        Ok(()) => get_cluster_params(State(state)).await.into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to persist cluster params");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist cluster params",
            )
                .into_response()
        }
    }
}

// ---- Manual paper entry (Task 1.6) ------------------------------------------

#[derive(Deserialize)]
struct PaperEnterBody {
    token: String,
}

#[derive(Serialize)]
struct PaperEnterResp {
    position_id: i64,
    token: String,
}

/// Open a paper position on a real launch so the exit machinery gets burn-in
/// before the entry engine (M4) exists. Rejected when killed.
async fn paper_enter(State(state): State<AppState>, Json(body): Json<PaperEnterBody>) -> Response {
    if state.control.is_killed() {
        return (
            StatusCode::CONFLICT,
            "kill switch is engaged; entries halted",
        )
            .into_response();
    }
    let token = body.token.trim().to_ascii_lowercase();
    match execution::paper_enter(
        &token,
        &state.cfg,
        &state.store,
        &state.events,
        &state.control,
        &state.registry,
        state.cfg.scout_entry_wei,
        None,
        None,
        None,
    )
    .await
    {
        Ok(position_id) => (
            StatusCode::CREATED,
            Json(PaperEnterResp { position_id, token }),
        )
            .into_response(),
        Err(e @ execution::PaperEnterError::UnknownLaunch) => {
            (StatusCode::NOT_FOUND, e.to_string()).into_response()
        }
        Err(
            e @ (execution::PaperEnterError::BadAddress | execution::PaperEnterError::NotSellable),
        ) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        Err(e) => {
            tracing::warn!(%token, %e, "paper-enter failed");
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

// ---- Manual live entry (Task 3.6) -------------------------------------------

#[derive(Deserialize)]
struct LiveEnterBody {
    token: String,
}

#[derive(Serialize)]
struct LiveEnterResp {
    position_id: i64,
    token: String,
}

/// Open a LIVE position on a real launch (manual hook — M5's automated
/// pipeline live entry is a separate, later milestone). Rejected when killed,
/// when in Paper mode (a live send should never be reachable while the
/// operator has the system set to paper), or when no wallet is configured.
async fn live_enter(State(state): State<AppState>, Json(body): Json<LiveEnterBody>) -> Response {
    if state.control.is_killed() {
        return (
            StatusCode::CONFLICT,
            "kill switch is engaged; entries halted",
        )
            .into_response();
    }
    if state.control.mode() == ExecMode::Paper {
        return (
            StatusCode::CONFLICT,
            "system is in paper mode; live entries are disabled",
        )
            .into_response();
    }
    let Some((hw, nonce)) = state.wallet.as_ref() else {
        return (
            StatusCode::CONFLICT,
            "no live wallet configured (HOT_WALLET_KEY unset)",
        )
            .into_response();
    };
    let token = body.token.trim().to_ascii_lowercase();
    match execution::live_enter(
        &token,
        &state.cfg,
        &state.store,
        &state.events,
        &state.control,
        &state.registry,
        hw,
        nonce,
        state.cfg.scout_entry_wei,
        None,
        None,
        None,
    )
    .await
    {
        Ok(position_id) => (
            StatusCode::CREATED,
            Json(LiveEnterResp { position_id, token }),
        )
            .into_response(),
        Err(e @ execution::PaperEnterError::UnknownLaunch) => {
            (StatusCode::NOT_FOUND, e.to_string()).into_response()
        }
        Err(
            e @ (execution::PaperEnterError::BadAddress
            | execution::PaperEnterError::NotSellable
            | execution::PaperEnterError::LiquidityDried(_)),
        ) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        Err(e) => {
            tracing::warn!(%token, %e, "live-enter failed");
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

// ---- Confirm mode (Task 4.4) -------------------------------------------------

#[derive(Serialize)]
struct PendingEntryView {
    id: i64,
    token_address: String,
    score: Option<i32>,
    funding_sources: Option<i32>,
    size_weth: f64,
    created_at_unix: i64,
    /// B2 (2026-07-26 plan): `Some` (the leader's address) for a
    /// copytrade-sourced proposal, `None` for a scanner-sourced one — lets
    /// the dashboard/Telegram tell the two apart at a glance.
    leader: Option<String>,
}

impl From<crate::types::PendingEntry> for PendingEntryView {
    fn from(p: crate::types::PendingEntry) -> Self {
        PendingEntryView {
            id: p.id,
            token_address: p.token_address,
            score: p.score,
            funding_sources: p.funding_sources,
            size_weth: p.size_weth,
            created_at_unix: p.created_at_unix,
            leader: p.leader,
        }
    }
}

async fn list_pending(State(state): State<AppState>) -> Response {
    match state.store.list_pending_entries().await {
        Ok(rows) => Json(
            rows.into_iter()
                .map(PendingEntryView::from)
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to list pending entries");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to list pending entries",
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct PendingIdBody {
    id: i64,
}

#[derive(Serialize)]
struct ApproveResp {
    pending_id: i64,
    position_id: i64,
}

/// Approve a proposed entry (confirm mode): run every guard the automated
/// entry path (Task 4.1/4.3) applies — staleness, "not already open", and
/// exposure limits — *before* atomically claiming the pending row, then send
/// a real LIVE entry (M5) using the score/funding signal captured at
/// proposal time. Requires a configured wallet — see the check above.
///
/// Order matters here (Bugbot review, 2026-07-13): `decide_pending_entry`'s
/// claim is terminal (a row can only ever be decided once), so anything that
/// should block the entry needs to happen — and, if blocking, itself decide
/// the row as rejected — *before* that claim. Doing it the other way around
/// (claim first, validate after) leaves a stale or over-exposed proposal
/// stuck `approved` forever with no position and no way to retry.
async fn approve_entry(State(state): State<AppState>, Json(body): Json<PendingIdBody>) -> Response {
    if state.control.is_killed() {
        return (
            StatusCode::CONFLICT,
            "kill switch is engaged; entries halted",
        )
            .into_response();
    }
    // Confirm-mode proposals exist to gate a LIVE send behind human approval
    // (see `pipeline::run`'s propose-vs-enter split) — approving one must
    // never silently fall back to a paper fill, which would look like a real
    // trade landed while spending no real money. Checked before the pending
    // row is even looked up, so a missing wallet never claims (and strands)
    // a proposal that could still be approved once the wallet is fixed.
    let Some((hw, nonce)) = state.wallet.as_ref() else {
        return (
            StatusCode::CONFLICT,
            "no live wallet configured (HOT_WALLET_KEY unset); cannot approve a live entry",
        )
            .into_response();
    };
    let pending = match state.store.get_pending_entry(body.id).await {
        Ok(Some(p)) => p,
        Ok(None) => return (StatusCode::NOT_FOUND, "pending entry not found").into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to look up pending entry");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to look up pending entry",
            )
                .into_response();
        }
    };
    if pending.status != "pending" {
        return (StatusCode::CONFLICT, "already decided").into_response();
    }

    let age_secs = (crate::execution::now_secs() as i64 - pending.created_at_unix).max(0) as u64;
    if age_secs > state.cfg.entry_max_age_secs {
        tracing::warn!(
            pending_id = pending.id,
            age_secs,
            "approval rejected: proposal too stale to act on"
        );
        return reject_and_report(
            &state,
            pending.id,
            StatusCode::GONE,
            "proposal too stale; rejected instead of entered",
        )
        .await;
    }

    let (open, snapshot) =
        execution::exposure_snapshot_for(&state.store, &pending.token_address).await;
    if open
        .iter()
        .any(|p| p.token_address == pending.token_address && p.state == "open")
    {
        tracing::warn!(pending_id = pending.id, token = %pending.token_address, "approval rejected: token already has an open position");
        return reject_and_report(
            &state,
            pending.id,
            StatusCode::CONFLICT,
            "token already has an open position",
        )
        .await;
    }
    let entry_size_weth = crate::execution::entry::wei_to_weth(state.cfg.scout_entry_wei);
    if let crate::execution::entry::EntryDecision::Skip(reason) =
        crate::execution::entry::check_exposure(
            entry_size_weth,
            &snapshot,
            &crate::execution::entry::ExposureLimits::from_control(&state.control, &state.cfg),
        )
    {
        tracing::warn!(
            pending_id = pending.id,
            reason,
            "approval rejected: exposure limits"
        );
        return reject_and_report(
            &state,
            pending.id,
            StatusCode::CONFLICT,
            "exposure limits reached",
        )
        .await;
    }

    // B2 (2026-07-26 plan): a copytrade-sourced proposal (migration `0027`,
    // `leader`/`pool_address`/`weth_is_token0` set together by
    // `execution::propose_copy_entry`) routes through live copy entry —
    // V4 via carried `route_plan_json` + `copy_v4_live_enter`, V3 via
    // `copy_live_enter`. V4 missing/invalid plan refuses loudly (never
    // silently falls back to V3). Prepare the V4 route/fill *before* the
    // terminal claim so a bad plan rejects instead of stranding `approved`.
    let copytrade = matches!(
        (
            &pending.leader,
            &pending.pool_address,
            pending.weth_is_token0
        ),
        (Some(_), Some(_), Some(_))
    );
    let mut v4_approve: Option<(
        crate::venues::RoutePlanRecord,
        execution::paper::Fill,
        String,
    )> = None;
    if copytrade {
        let leader_address = pending.leader.as_ref().expect("copytrade");
        let pool_address = pending.pool_address.as_ref().expect("copytrade");
        let linked = match state.store.get_leader_trade_for_pending(pending.id).await {
            Ok(row) => row,
            Err(e) => {
                tracing::error!(
                    ?e,
                    pending_id = pending.id,
                    "failed to load linked leader trade for approve"
                );
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to load linked leader trade for approve",
                )
                    .into_response();
            }
        };
        if execution::copy_pending_is_v4(pool_address, linked.as_ref()) {
            let Some(linked) = linked.as_ref() else {
                return reject_and_report(
                    &state,
                    pending.id,
                    StatusCode::CONFLICT,
                    "V4 confirm approval requires a linked leader trade carrying route_plan_json; refusing (not falling back to V3)",
                )
                .await;
            };
            let record = match execution::verified_v4_route_for_approve(
                &pending.token_address,
                linked.route_plan_json.as_ref(),
            ) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(pending_id = pending.id, %e, "V4 confirm approval refused: route plan");
                    return reject_and_report(
                        &state,
                        pending.id,
                        StatusCode::CONFLICT,
                        &format!("V4 confirm approval refused: {e}"),
                    )
                    .await;
                }
            };
            let leader_cfg = state.roster.find(leader_address);
            let size_weth = leader_cfg
                .as_ref()
                .map(|l| l.size_weth)
                .unwrap_or(pending.size_weth);
            let fill = match execution::authorize_v4_approve_fill(
                &state.cfg,
                &pending.token_address,
                &record,
                linked,
                size_weth,
            )
            .await
            {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!(pending_id = pending.id, %e, "V4 confirm approval refused: gate fill");
                    return reject_and_report(
                        &state,
                        pending.id,
                        StatusCode::CONFLICT,
                        &format!("V4 confirm approval refused: {e}"),
                    )
                    .await;
                }
            };
            v4_approve = Some((record, fill, leader_address.clone()));
        }
    }

    // Every blocking guard has passed — claim the row now, right before the
    // one remaining step (live enter) that can still fail for reasons
    // unrelated to any of the above (rare: transient sim/store error). See
    // `Store::set_pending_entry_position`'s doc comment for how that
    // residual case stays auditable.
    let pending = match state.store.decide_pending_entry(body.id, true).await {
        Ok(Some(p)) => p,
        Ok(None) => return (StatusCode::CONFLICT, "already decided").into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to decide pending entry");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to decide pending entry",
            )
                .into_response();
        }
    };

    // Track V4 so unexplained live failures on this path can halt new V4
    // entries the same way watcher EnterLive does (classify + disable_new_v4).
    let v4_live_approve = v4_approve.is_some();
    let entry_result = if let Some((record, fill, leader_address)) = v4_approve.as_ref() {
        let leader_cfg = state.roster.find(leader_address);
        let is_tp_half_hold = leader_cfg
            .as_ref()
            .map(|l| l.exit_mode == "tp_half_hold")
            .unwrap_or(false);
        let entry_leader = execution::EntryLeader {
            address: leader_address.as_str(),
            exit_policy: leader_cfg
                .as_ref()
                .map(|l| l.exit_policy_str())
                .unwrap_or("ladder"),
            personal_tp_mult: leader_cfg
                .as_ref()
                .filter(|_| is_tp_half_hold)
                .map(|l| l.personal_tp_mult),
            personal_tp_pct: leader_cfg
                .as_ref()
                .filter(|_| is_tp_half_hold)
                .map(|l| l.personal_tp_pct),
            max_hold_secs: leader_cfg.as_ref().and_then(|l| l.max_hold_secs),
            stop_loss_enabled: leader_cfg
                .as_ref()
                .map(|l| l.stop_loss_enabled)
                .unwrap_or(true),
            cluster_peer_wallet: None,
        };
        execution::copy_v4_live_enter(
            &pending.token_address,
            entry_leader,
            record,
            fill,
            &state.cfg,
            &state.store,
            &state.events,
            &state.control,
            &state.registry,
            hw,
            nonce,
            // Human approval delay dwarfs WS timing — clock the live send only.
            crate::execution::now_unix_ms(),
        )
        .await
        .map(|(id, _ws_to_tx_sent_ms)| id)
    } else if let (Some(leader_address), Some(pool_address), Some(weth_is_token0)) = (
        &pending.leader,
        &pending.pool_address,
        pending.weth_is_token0,
    ) {
        // Re-resolve the leader's CURRENT roster config (size, exit policy)
        // rather than anything frozen at proposal time — same "decided live,
        // not by a stored value" precedent `scout_entry_wei` already sets for
        // the scanner path (see `PendingEntry`'s doc comment). A leader
        // removed from the roster between proposing and approving falls
        // back to the plain ladder policy with no personal TP/max-hold
        // override, rather than failing the approval outright.
        let leader_cfg = state.roster.find(leader_address);
        let is_tp_half_hold = leader_cfg
            .as_ref()
            .map(|l| l.exit_mode == "tp_half_hold")
            .unwrap_or(false);
        let size_weth = leader_cfg
            .as_ref()
            .map(|l| l.size_weth)
            .unwrap_or(pending.size_weth);
        let entry_leader = execution::EntryLeader {
            address: leader_address,
            exit_policy: leader_cfg
                .as_ref()
                .map(|l| l.exit_policy_str())
                .unwrap_or("ladder"),
            personal_tp_mult: leader_cfg
                .as_ref()
                .filter(|_| is_tp_half_hold)
                .map(|l| l.personal_tp_mult),
            personal_tp_pct: leader_cfg
                .as_ref()
                .filter(|_| is_tp_half_hold)
                .map(|l| l.personal_tp_pct),
            max_hold_secs: leader_cfg.as_ref().and_then(|l| l.max_hold_secs),
            stop_loss_enabled: leader_cfg
                .as_ref()
                .map(|l| l.stop_loss_enabled)
                .unwrap_or(true),
            cluster_peer_wallet: None,
        };

        // V2 confirm: venue_registry row (written at propose time) distinguishes
        // V2 from V3. Re-sim cold, then copy_v2_live_enter — never V3 RadarSwapper.
        let v2_route = state
            .store
            .get_venue_registry_by_venue(&pending.token_address, "v2")
            .await
            .ok()
            .flatten();
        let is_v2 = v2_route
            .as_ref()
            .and_then(|r| r.pool_address.as_ref())
            .map(|p| p.eq_ignore_ascii_case(pool_address))
            .unwrap_or(false);

        if is_v2 {
            let fee_bps = v2_route
                .as_ref()
                .and_then(|r| r.fee_tier)
                .map(|f| f as u64)
                .unwrap_or(crate::execution::route::DEFAULT_V2_FEE_BPS);
            let pool: alloy::primitives::Address = match pool_address.parse() {
                Ok(p) => p,
                Err(_) => {
                    return reject_and_report(
                        &state,
                        pending.id,
                        StatusCode::BAD_REQUEST,
                        "unparseable V2 pool address",
                    )
                    .await;
                }
            };
            let token: alloy::primitives::Address = match pending.token_address.parse() {
                Ok(t) => t,
                Err(_) => {
                    return reject_and_report(
                        &state,
                        pending.id,
                        StatusCode::BAD_REQUEST,
                        "unparseable token address",
                    )
                    .await;
                }
            };
            let weth: alloy::primitives::Address = match crate::detector::WETH.parse() {
                Ok(w) => w,
                Err(_) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "WETH constant unparseable",
                    )
                        .into_response();
                }
            };
            let amount_in_wei = crate::copytrade::weth_to_wei(size_weth);
            let sim = match crate::venues::simulate_v2_round_trip(crate::venues::V2SimParams {
                rpc_url: crate::execution::pick_rpc(&state.cfg),
                pool,
                token,
                weth,
                weth_is_token0,
                fee_bps,
                weth_in_wei: amount_in_wei,
            })
            .await
            {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(pending_id = pending.id, ?e, "V2 confirm re-sim failed");
                    return reject_and_report(
                        &state,
                        pending.id,
                        StatusCode::CONFLICT,
                        &format!("V2 confirm re-sim failed: {e}"),
                    )
                    .await;
                }
            };
            let tokens = sim.tokens_out.to_string().parse::<f64>().unwrap_or(0.0) / 1e18;
            if !crate::execution::paper::buy_fill_is_actionable(
                sim.buy_ok,
                sim.sell_ok,
                sim.haircut_bps,
                tokens,
            ) {
                return reject_and_report(
                    &state,
                    pending.id,
                    StatusCode::CONFLICT,
                    "V2 confirm re-sim refused (unsellable/dust)",
                )
                .await;
            }
            let fill = crate::execution::paper::Fill {
                tokens,
                weth: size_weth,
                price_weth_per_token: if tokens > 0.0 {
                    size_weth / tokens
                } else {
                    0.0
                },
                haircut_bps: sim.haircut_bps,
                ok: true,
                tx_hash: None,
                gas_weth: None,
            };
            execution::copy_v2_live_enter(
                &pending.token_address,
                pool_address,
                weth_is_token0,
                fee_bps,
                entry_leader,
                &fill,
                &state.cfg,
                &state.store,
                &state.events,
                &state.control,
                &state.registry,
                hw,
                nonce,
                crate::execution::now_unix_ms(),
            )
            .await
            .map(|(id, _)| id)
        } else {
        execution::copy_live_enter(
            &pending.token_address,
            pool_address,
            weth_is_token0,
            entry_leader,
            &state.cfg,
            &state.store,
            &state.events,
            &state.control,
            &state.registry,
            hw,
            nonce,
            crate::copytrade::weth_to_wei(size_weth),
            pending.mc_weth,
            // A6: not a WS-arrival timestamp here (the human approval delay
            // dwarfs anything worth measuring) — starting the clock now
            // isolates exactly the part A6 cares about: the live send's own
            // sign+broadcast+receipt-wait cost.
            crate::execution::now_unix_ms(),
        )
        .await
        .map(|(id, _ws_to_tx_sent_ms)| id)
        }
    } else {
        execution::live_enter(
            &pending.token_address,
            &state.cfg,
            &state.store,
            &state.events,
            &state.control,
            &state.registry,
            hw,
            nonce,
            state.cfg.scout_entry_wei,
            pending.score,
            pending.funding_sources,
            pending.mc_weth,
        )
        .await
    };

    match entry_result {
        Ok(position_id) => {
            if let Err(e) = state
                .store
                .set_pending_entry_position(pending.id, position_id)
                .await
            {
                tracing::warn!(
                    pending_id = pending.id,
                    position_id,
                    ?e,
                    "failed to record pending entry's resulting position"
                );
            }
            execution::broadcast_event(
                &state.events,
                &execution::PositionEvent::EntryDecided {
                    pending_id: pending.id,
                    token_address: pending.token_address,
                    approved: true,
                    position_id: Some(position_id),
                },
            );
            (
                StatusCode::CREATED,
                Json(ApproveResp {
                    pending_id: pending.id,
                    position_id,
                }),
            )
                .into_response()
        }
        Err(e) => {
            // The row stays terminally `approved` with `position_id` still
            // NULL — see `Store::set_pending_entry_position`'s doc comment.
            // No `EntryDecided` broadcast here: the HTTP error response
            // below is what actually reaches the Telegram tapper (via the
            // callback handler's error path), and broadcasting `approved:
            // false` for a row the DB still calls `approved` would just be
            // a second, contradictory signal.
            if v4_live_approve {
                let (reason, halt) = crate::copytrade::watcher::classify_v4_entry_error(&e);
                tracing::warn!(
                    pending_id = pending.id,
                    %e,
                    reason,
                    halt,
                    "V4 confirm approve live entry failed; no paper fallback"
                );
                if halt {
                    crate::copytrade::watcher::halt_v4_entries_after_unexplained_failure(
                        &state.control,
                        &state.store,
                        reason,
                    )
                    .await;
                }
            } else {
                tracing::warn!(pending_id = pending.id, %e, "approved entry failed to open");
            }
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

/// Atomically reject a pending row and report `msg` back to the caller,
/// broadcasting the same `EntryDecided` event a normal `/control/reject`
/// tap would produce so the Telegram UI updates consistently either way.
async fn reject_and_report(
    state: &AppState,
    id: i64,
    status: StatusCode,
    msg: impl AsRef<str>,
) -> Response {
    match state.store.decide_pending_entry(id, false).await {
        Ok(Some(p)) => {
            execution::broadcast_event(
                &state.events,
                &execution::PositionEvent::EntryDecided {
                    pending_id: p.id,
                    token_address: p.token_address,
                    approved: false,
                    position_id: None,
                },
            );
        }
        Ok(None) => {
            // Raced with another decision between our pre-check and here;
            // nothing more to do — whichever decision won is what stands.
        }
        Err(e) => tracing::error!(?e, pending_id = id, "failed to reject pending entry"),
    }
    (status, msg.as_ref().to_owned()).into_response()
}

async fn reject_entry(State(state): State<AppState>, Json(body): Json<PendingIdBody>) -> Response {
    match state.store.decide_pending_entry(body.id, false).await {
        Ok(Some(p)) => {
            execution::broadcast_event(
                &state.events,
                &execution::PositionEvent::EntryDecided {
                    pending_id: p.id,
                    token_address: p.token_address,
                    approved: false,
                    position_id: None,
                },
            );
            StatusCode::OK.into_response()
        }
        Ok(None) => (StatusCode::CONFLICT, "already decided or not found").into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to reject pending entry");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to reject pending entry",
            )
                .into_response()
        }
    }
}

// ---- Admin force-close (operator: get me out of a stuck position) ----------

#[derive(Deserialize)]
struct ForceCloseBody {
    position_id: i64,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ForceCloseResp {
    /// The sell filled; position is closed.
    Closed {
        position_id: i64,
        weth_out: f64,
        pnl_weth: f64,
    },
    /// Unsellable even at the widest slippage rung; closed-dirty after the
    /// normal bounded give-up. Tokens remain in the swapper (`sweepToken`).
    GaveUp { position_id: i64, weth_out: f64 },
    /// A manager IS running this position but hasn't resolved the request
    /// within the bounded wait below — it keeps retrying in the background
    /// (same give-up timer as any other exit) rather than the request
    /// hanging indefinitely. Poll `GET /control/pending`/the dashboard, or
    /// just retry this call, to see the eventual outcome.
    StillTrying { position_id: i64 },
    /// No manager was reachable for this position (e.g. its watcher task
    /// exited early on a setup failure without marking the row closed — see
    /// `manager::manage_position`'s early-return paths) even though the row
    /// is still `open`/`exiting` in the DB. Closed directly here instead,
    /// since there's nothing left running to ask. For a LIVE position this
    /// does NOT sell anything on-chain — any tokens stay in the swapper,
    /// recoverable later via the `sweep_dust`/`sell_dust` CLIs.
    ClosedOrphaned { position_id: i64 },
}

/// How long to wait for a reachable manager to resolve a force-close before
/// telling the caller it's still in progress rather than blocking the HTTP
/// request. A healthy sell resolves on the very next rug tick (≤`RUG_CHECK_INTERVAL`,
/// currently 3s) since `execute_sell` already walks the full slippage ladder
/// in one call; this is generous headroom above that for a slow RPC round trip.
const FORCE_CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// `POST /control/force-close {"position_id": N}` — sell out of position `N`
/// right now, bypassing the normal exit policy (TP ladder/trailing/stop/rug
/// checks). Two paths depending on whether the position's manager task is
/// still reachable:
/// - **Reachable** (the common case): send it a [`execution::ManagerCommand::ForceClose`]
///   and wait up to [`FORCE_CLOSE_WAIT`] for the outcome. The manager's own
///   bounded give-up (`EXIT_GIVEUP_SECS`, 120s) keeps running in the
///   background past that wait if the sell keeps failing, so this call
///   returning `StillTrying` does not mean the position is abandoned.
/// - **Unreachable** (orphaned — no manager is running for this open/exiting
///   row): mark it closed directly, mirroring the existing
///   `recon_missing_balance` dirty-close pattern. Does not attempt a sell.
async fn force_close(State(state): State<AppState>, Json(body): Json<ForceCloseBody>) -> Response {
    let pos = match state.store.get_position(body.position_id).await {
        Ok(Some(p)) => p,
        Ok(None) => return (StatusCode::NOT_FOUND, "position not found").into_response(),
        Err(e) => {
            tracing::error!(
                ?e,
                position = body.position_id,
                "force-close: failed to look up position"
            );
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to look up position",
            )
                .into_response();
        }
    };
    if pos.state == "closed" {
        return (StatusCode::CONFLICT, "position is already closed").into_response();
    }

    let (reply_tx, reply_rx) = oneshot::channel();
    if state.registry.try_send(
        pos.id,
        execution::ManagerCommand::ForceClose { reply: reply_tx },
    ) {
        tracing::warn!(position = pos.id, token = %pos.token_address, "admin force-close: command sent to running manager");
        match tokio::time::timeout(FORCE_CLOSE_WAIT, reply_rx).await {
            Ok(Ok(execution::ForceCloseOutcome::Closed { weth_out, pnl_weth })) => (
                StatusCode::OK,
                Json(ForceCloseResp::Closed {
                    position_id: pos.id,
                    weth_out,
                    pnl_weth,
                }),
            )
                .into_response(),
            Ok(Ok(execution::ForceCloseOutcome::GaveUp { weth_out })) => (
                StatusCode::OK,
                Json(ForceCloseResp::GaveUp {
                    position_id: pos.id,
                    weth_out,
                }),
            )
                .into_response(),
            // Channel dropped without a reply (manager task panicked/exited
            // mid-flight) — treat exactly like a timeout: the position may
            // still be open, nothing more this request can do about it.
            Ok(Err(_)) | Err(_) => (
                StatusCode::ACCEPTED,
                Json(ForceCloseResp::StillTrying {
                    position_id: pos.id,
                }),
            )
                .into_response(),
        }
    } else {
        // No manager reachable for a still-open row. Close it directly so it
        // stops looking "open but unmanaged" — see the doc comment above on
        // why this never attempts a sell.
        tracing::error!(position = pos.id, token = %pos.token_address, "admin force-close: no manager reachable for an open position; closing directly (orphaned)");
        let update = crate::types::PositionUpdate {
            id: pos.id,
            state: "closed".to_string(),
            size_tokens: pos.size_tokens,
            weth_out: pos.weth_out,
            peak_price_weth: pos.peak_price_weth,
            ladder_stage: pos.ladder_stage,
            close_reason: Some("manual_force_close_orphaned".to_string()),
        };
        if let Err(e) = state.store.update_position_state(&update).await {
            tracing::error!(
                position = pos.id,
                ?e,
                "force-close: failed to persist orphaned close"
            );
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to close orphaned position",
            )
                .into_response();
        }
        let pnl = pos.weth_out - pos.size_weth_in;
        execution::broadcast_event(
            &state.events,
            &execution::PositionEvent::Exited {
                position_id: pos.id,
                token_address: pos.token_address.clone(),
                reason: "manual_force_close_orphaned",
                weth_out: pos.weth_out,
                size_weth_in: pos.size_weth_in,
                pnl_weth: pnl,
            },
        );
        (
            StatusCode::OK,
            Json(ForceCloseResp::ClosedOrphaned {
                position_id: pos.id,
            }),
        )
            .into_response()
    }
}

// ---- Copytrade roster admin (M4) --------------------------------------------
//
// Mirrors the `ControlState` (kill/mode) admin pattern exactly: every
// mutation writes the `leaders` row first, then the in-memory `RosterState`
// mirror (see that type's doc comment) — join the existing
// `require_admin_token` group above. `leader_watcher` snapshots the roster
// immediately rebuilds its subscriptions when the roster generation changes.

#[derive(Serialize)]
struct LeaderView {
    #[serde(flatten)]
    config: crate::types::LeaderConfig,
    open_positions: i64,
    realized_pnl_weth: f64,
}

/// `GET /control/leaders` — roster + per-leader params + live status (open
/// positions, realized paper/live PnL) per the plan's "Runtime-editable
/// roster" bullet. A per-leader stats lookup failure degrades to zeros
/// rather than failing the whole list — one bad row shouldn't blank the
/// admin panel.
async fn list_leaders(State(state): State<AppState>) -> Response {
    let leaders = state.roster.leaders();
    let mut views = Vec::with_capacity(leaders.len());
    for config in leaders {
        let (open_positions, realized_pnl_weth) = match state
            .store
            .leader_stats(&config.address)
            .await
        {
            Ok(stats) => stats,
            Err(e) => {
                tracing::warn!(address = %config.address, ?e, "failed to load leader live status; defaulting to zeros");
                (0, 0.0)
            }
        };
        views.push(LeaderView {
            config,
            open_positions,
            realized_pnl_weth,
        });
    }
    Json(views).into_response()
}

/// `POST /control/leaders` — add or update one leader (upsert), body is a
/// full [`crate::types::LeaderConfig`]. Validates the address and exit_mode
/// the same way `roster::parse_one_leader` does for `COPY_LEADERS`, so a
/// malformed dashboard edit fails the same way a malformed env var would.
async fn upsert_leader(
    State(state): State<AppState>,
    Json(body): Json<crate::types::LeaderConfig>,
) -> Response {
    let address = body.address.trim().to_ascii_lowercase();
    if address.parse::<Address>().is_err() {
        return (StatusCode::BAD_REQUEST, "address is not a valid 0x-address").into_response();
    }
    if !crate::types::VALID_EXIT_MODES.contains(&body.exit_mode.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            format!(
                "exit_mode must be one of {:?}",
                crate::types::VALID_EXIT_MODES
            ),
        )
            .into_response();
    }
    if !crate::types::VALID_COPY_ROLES.contains(&body.copy_role.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            format!(
                "copy_role must be one of {:?}",
                crate::types::VALID_COPY_ROLES
            ),
        )
            .into_response();
    }
    if body.max_revm_price_gap_bps < 0 || body.max_haircut_bps < 0 {
        return (
            StatusCode::BAD_REQUEST,
            "simulated-fill gate limits must be non-negative bps values",
        )
            .into_response();
    }
    if body.exit_mode == "tp_half_hold"
        && (body.personal_tp_mult <= 1.0 || !(1..=100).contains(&body.personal_tp_pct))
    {
        return (
            StatusCode::BAD_REQUEST,
            "tp_half_hold requires personal_tp_mult > 1.0 and personal_tp_pct in 1..=100",
        )
            .into_response();
    }
    // Bounded so a typo can't park capital indefinitely (or, at the low end,
    // decay a position out before it can do anything). `None` = inherit the
    // global `MAX_HOLD_SECS`, which is the default and needs no bound here.
    if let Some(secs) = body.max_hold_secs {
        if !(60..=86_400).contains(&secs) {
            return (
                StatusCode::BAD_REQUEST,
                "max_hold_secs must be between 60 and 86400 seconds, or omitted to use the global default",
            )
                .into_response();
        }
    }
    let leader = crate::types::LeaderConfig { address, ..body };
    match state.roster.upsert(&state.store, leader.clone()).await {
        Ok(()) => (StatusCode::OK, Json(leader)).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to upsert leader");
            (StatusCode::INTERNAL_SERVER_ERROR, "failed to upsert leader").into_response()
        }
    }
}

#[derive(Deserialize)]
struct ToggleLeaderBody {
    address: String,
    enabled: bool,
}

/// `POST /control/leaders/toggle` — enable/disable without deleting (keeps
/// history + stats). See the plan's "Safety semantic" note: this only stops
/// NEW entries from the leader; any position it already opened keeps its
/// normal exit policy (and `LeaderSell` mirroring, if still `mirror` mode)
/// until it closes.
async fn toggle_leader(
    State(state): State<AppState>,
    Json(body): Json<ToggleLeaderBody>,
) -> Response {
    let address = body.address.trim().to_ascii_lowercase();
    if state.roster.find(&address).is_none() {
        return (StatusCode::NOT_FOUND, "leader not found").into_response();
    }
    match state
        .roster
        .set_enabled(&state.store, &address, body.enabled)
        .await
    {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => {
            tracing::error!(?e, %address, "failed to toggle leader");
            (StatusCode::INTERNAL_SERVER_ERROR, "failed to toggle leader").into_response()
        }
    }
}

/// `DELETE /control/leaders/:addr` — remove from the roster entirely. Never
/// touches `positions.entry_leader` (see `Store::delete_leader`'s doc
/// comment) — historical PnL for this leader stays attributed even after
/// it's gone from the roster.
async fn delete_leader(
    State(state): State<AppState>,
    axum::extract::Path(addr): axum::extract::Path<String>,
) -> Response {
    let address = addr.trim().to_ascii_lowercase();
    if state.roster.find(&address).is_none() {
        return (StatusCode::NOT_FOUND, "leader not found").into_response();
    }
    match state.roster.remove(&state.store, &address).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => {
            tracing::error!(?e, %address, "failed to delete leader");
            (StatusCode::INTERNAL_SERVER_ERROR, "failed to delete leader").into_response()
        }
    }
}

#[derive(Deserialize)]
struct LeaderTradesQuery {
    leader: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

/// Default/cap for `GET /control/leader-trades`'s `limit` query param — the
/// dashboard panel's page size (default 10, hard-capped at 50). A caller
/// asking for more than the max gets clamped rather than erroring, same
/// "don't let a bad input hammer the DB" posture as everywhere else
/// admin-facing in this file.
const LEADER_TRADES_DEFAULT_LIMIT: i64 = 10;
const LEADER_TRADES_MAX_LIMIT: i64 = 50;

/// `GET /control/leader-trades[?leader=0x..][&limit=N][&offset=N]` — the
/// "copied trade" view (see the plan's shadow-measurement section): the
/// leader's OWN observed fill next to whatever we did about it (position
/// opened or not), not just our resulting position row. Complements
/// `GET /control/leaders`' aggregate open/PnL stats with the underlying
/// per-trade detail. Response is `{ items, total }` for dashboard pagination.
async fn list_leader_trades(
    State(state): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<LeaderTradesQuery>,
) -> Response {
    let limit = q
        .limit
        .unwrap_or(LEADER_TRADES_DEFAULT_LIMIT)
        .clamp(1, LEADER_TRADES_MAX_LIMIT);
    let offset = q.offset.unwrap_or(0).max(0);
    let leader = q.leader.as_deref().map(|s| s.trim().to_ascii_lowercase());
    match state
        .store
        .list_leader_trades(leader.as_deref(), limit, offset)
        .await
    {
        Ok((items, total)) => Json(crate::types::LeaderTradesPage { items, total }).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to list leader trades");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to list leader trades",
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct ClusterEventsQuery {
    token: Option<String>,
    leader_wallet: Option<String>,
    event_type: Option<String>,
    skip_reason: Option<String>,
    since_ms: Option<i64>,
    until_ms: Option<i64>,
    limit: Option<i64>,
}

const CLUSTER_EVENTS_DEFAULT_LIMIT: i64 = 100;
const CLUSTER_EVENTS_MAX_LIMIT: i64 = 1_000;

/// `GET /cluster-events[?token=][&leader_wallet=][&event_type=][&skip_reason=][&since_ms=][&until_ms=][&limit=N]`
/// — cluster audit trail (migration `0041`). Newest first. Used by the Cluster
/// dashboard tab; Task 6+ is what writes the rows this reads.
async fn get_cluster_events(
    State(state): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<ClusterEventsQuery>,
) -> Response {
    let limit = q
        .limit
        .unwrap_or(CLUSTER_EVENTS_DEFAULT_LIMIT)
        .clamp(1, CLUSTER_EVENTS_MAX_LIMIT);
    let token = q
        .token
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let leader_wallet = q
        .leader_wallet
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let event_type = q
        .event_type
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let skip_reason = q
        .skip_reason
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    match state
        .store
        .list_cluster_events(&crate::types::ClusterEventFilter {
            token,
            leader_wallet,
            event_type: event_type.map(|s| s.to_string()),
            skip_reason: skip_reason.map(|s| s.to_string()),
            since_ms: q.since_ms,
            until_ms: q.until_ms,
            limit,
        })
        .await
    {
        Ok(items) => Json::<Vec<crate::types::ClusterEvent>>(items).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to list cluster events");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to list cluster events",
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct LeaderHistoryQuery {
    leader: Option<String>,
    limit: Option<i64>,
}

/// `GET /control/leaders/history[?leader=0x..][&limit=N]` — recorded roster
/// changes, newest first (migration `0030`). The question this answers is
/// "were we watching this leader at time T": a gap in `leader_trades` means
/// something very different if the leader was disabled at the time, and
/// `leaders.updated_at` alone cannot tell those apart.
async fn leader_config_history(
    State(state): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<LeaderHistoryQuery>,
) -> Response {
    let leader = q.leader.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let limit = q.limit.unwrap_or(100);
    match state
        .store
        .leader_config_events(leader.as_deref(), limit)
        .await
    {
        Ok(items) => Json::<Vec<crate::types::LeaderConfigEvent>>(items).into_response(),
        Err(e) => {
            tracing::error!(?e, "failed to list leader config history");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to list leader config history",
            )
                .into_response()
        }
    }
}

// ---- Wallet balance (dashboard) ---------------------------------------------

#[derive(Serialize)]
struct AddrBalance {
    address: String,
    eth: f64,
    weth: f64,
}

#[derive(Serialize)]
struct WalletBalanceView {
    configured: bool,
    hot_wallet: Option<AddrBalance>,
    /// V3 `RadarSwapper` — working capital is **WETH** (via `fund_swapper` wrap).
    swapper: Option<AddrBalance>,
    /// V2 `RadarSwapperV2` — working capital is **WETH**, same as V3.
    /// Optional on the terminal type (`swapper_v2?`) so older cores still
    /// deserialize; always present from this core once deployed.
    swapper_v2: Option<AddrBalance>,
    /// V4 `RadarSwapperV4` — working capital is **native ETH** float.
    swapper_v4: Option<AddrBalance>,
}

/// Live ETH+WETH balance for the hot wallet and (if deployed) the V2/V3/V4
/// swappers — backs the dashboard's live-balance widget. `configured: false`
/// (no address fields) on a paper-only deployment (no `HOT_WALLET_KEY`) rather
/// than an error, so the dashboard can render that state gracefully.
async fn wallet_balance(State(state): State<AppState>) -> Response {
    let Some((hw, _nonce)) = state.wallet.as_ref() else {
        return Json(WalletBalanceView {
            configured: false,
            hot_wallet: None,
            swapper: None,
            swapper_v2: None,
            swapper_v4: None,
        })
        .into_response();
    };
    let weth: Address = match crate::detector::WETH.parse() {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(?e, "WETH address constant failed to parse");
            return (StatusCode::INTERNAL_SERVER_ERROR, "bad WETH address").into_response();
        }
    };

    let parse_opt = |raw: &str| -> Option<Address> {
        let t = raw.trim();
        if t.is_empty() {
            None
        } else {
            t.parse().ok()
        }
    };
    let swapper_v2 = parse_opt(&state.cfg.swapper_v2_address);
    let swapper_v3 = parse_opt(&state.cfg.swapper_address);
    let swapper_v4 = parse_opt(&state.cfg.swapper_v4_address);

    let hot_fut = read_eth_weth_balance(&hw.rpc_url, weth, hw.address);
    let v2_fut = async {
        match swapper_v2 {
            Some(addr) => Some((addr, read_eth_weth_balance(&hw.rpc_url, weth, addr).await)),
            None => None,
        }
    };
    let v3_fut = async {
        match swapper_v3 {
            Some(addr) => Some((addr, read_eth_weth_balance(&hw.rpc_url, weth, addr).await)),
            None => None,
        }
    };
    let v4_fut = async {
        match swapper_v4 {
            Some(addr) => Some((addr, read_eth_weth_balance(&hw.rpc_url, weth, addr).await)),
            None => None,
        }
    };
    let (hot_wallet_res, v2_res, v3_res, v4_res) = tokio::join!(hot_fut, v2_fut, v3_fut, v4_fut);

    let to_view = |addr: Address, res: Result<(f64, f64), _>, label: &str| -> Option<AddrBalance> {
        match res {
            Ok((eth, weth_bal)) => Some(AddrBalance {
                address: format!("{addr:?}"),
                eth,
                weth: weth_bal,
            }),
            Err(e) => {
                tracing::warn!(?e, %addr, "failed to read {label} balance");
                None
            }
        }
    };

    let hot_wallet = match hot_wallet_res {
        Ok((eth, weth_bal)) => Some(AddrBalance {
            address: format!("{:?}", hw.address),
            eth,
            weth: weth_bal,
        }),
        Err(e) => {
            tracing::warn!(?e, "failed to read hot wallet balance");
            None
        }
    };
    let swapper_v2 = match v2_res {
        Some((addr, res)) => to_view(addr, res, "V2 swapper"),
        None => None,
    };
    let swapper = match v3_res {
        Some((addr, res)) => to_view(addr, res, "V3 swapper"),
        None => None,
    };
    let swapper_v4 = match v4_res {
        Some((addr, res)) => to_view(addr, res, "V4 swapper"),
        None => None,
    };

    Json(WalletBalanceView {
        configured: true,
        hot_wallet,
        swapper,
        swapper_v2,
        swapper_v4,
    })
    .into_response()
}

#[derive(Deserialize)]
struct WalletTransferBody {
    from: String,
    to: String,
    amount_eth: f64,
}

/// Allowlisted Hot ↔ V2 ↔ V3 ↔ V4 float move. Auth + kill gate match other admin
/// money paths; multi-step failures still return completed `txs`.
async fn wallet_transfer(
    State(state): State<AppState>,
    Json(body): Json<WalletTransferBody>,
) -> Response {
    use execution::treasury::{plan, Balances, FloatBucket, TransferExecError, TransferPlanError};
    use serde_json::json;

    let err_json = |status: StatusCode, message: String, txs: &[String]| -> Response {
        let mut body = json!({ "error": message });
        if !txs.is_empty() {
            body["txs"] = json!(txs);
        }
        (status, Json(body)).into_response()
    };

    let Some((hw, nonce)) = state.wallet.as_ref() else {
        return err_json(
            StatusCode::CONFLICT,
            TransferExecError::NoWallet.message(),
            &[],
        );
    };

    let from: FloatBucket = match body.from.trim().parse() {
        Ok(b) => b,
        Err(()) => {
            return err_json(
                StatusCode::BAD_REQUEST,
                "from must be hot|v2|v3|v4".into(),
                &[],
            );
        }
    };
    let to: FloatBucket = match body.to.trim().parse() {
        Ok(b) => b,
        Err(()) => {
            return err_json(
                StatusCode::BAD_REQUEST,
                "to must be hot|v2|v3|v4".into(),
                &[],
            );
        }
    };

    let weth: Address = match crate::detector::WETH.parse() {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(?e, "WETH address constant failed to parse");
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "bad WETH address".into(),
                &[],
            );
        }
    };

    let parse_opt = |raw: &str| -> Option<Address> {
        let t = raw.trim();
        if t.is_empty() {
            None
        } else {
            t.parse().ok()
        }
    };
    let swapper_v2 = parse_opt(&state.cfg.swapper_v2_address);
    let swapper_v3 = parse_opt(&state.cfg.swapper_address);
    let swapper_v4 = parse_opt(&state.cfg.swapper_v4_address);

    let hot_fut = read_eth_weth_balance(&hw.rpc_url, weth, hw.address);
    let v2_fut = async {
        match swapper_v2 {
            Some(addr) => Some(read_eth_weth_balance(&hw.rpc_url, weth, addr).await),
            None => None,
        }
    };
    let v3_fut = async {
        match swapper_v3 {
            Some(addr) => Some(read_eth_weth_balance(&hw.rpc_url, weth, addr).await),
            None => None,
        }
    };
    let v4_fut = async {
        match swapper_v4 {
            Some(addr) => Some(read_eth_weth_balance(&hw.rpc_url, weth, addr).await),
            None => None,
        }
    };
    let (hot_res, v2_res, v3_res, v4_res) = tokio::join!(hot_fut, v2_fut, v3_fut, v4_fut);

    let hot_eth = match hot_res {
        Ok((eth, _)) => eth,
        Err(e) => {
            return err_json(
                StatusCode::BAD_GATEWAY,
                format!("failed to read hot balance: {e}"),
                &[],
            );
        }
    };
    let v2_weth = match v2_res {
        None => 0.0,
        Some(Ok((_, w))) => w,
        Some(Err(e)) => {
            return err_json(
                StatusCode::BAD_GATEWAY,
                format!("failed to read V2 balance: {e}"),
                &[],
            );
        }
    };
    let v3_weth = match v3_res {
        None => 0.0,
        Some(Ok((_, w))) => w,
        Some(Err(e)) => {
            return err_json(
                StatusCode::BAD_GATEWAY,
                format!("failed to read V3 balance: {e}"),
                &[],
            );
        }
    };
    let v4_eth = match v4_res {
        None => 0.0,
        Some(Ok((eth, _))) => eth,
        Some(Err(e)) => {
            return err_json(
                StatusCode::BAD_GATEWAY,
                format!("failed to read V4 balance: {e}"),
                &[],
            );
        }
    };

    let balances = Balances {
        hot_eth,
        v2_weth,
        v3_weth,
        v4_eth,
    };
    let xfer_plan = match plan(from, to, body.amount_eth, &balances) {
        Ok(p) => p,
        Err(e) => {
            return err_json(
                StatusCode::BAD_REQUEST,
                TransferPlanError::as_str(e).into(),
                &[],
            );
        }
    };

    match execution::treasury::execute(&state.cfg, hw, nonce, &state.control, &xfer_plan, &balances)
        .await
    {
        Ok(result) => Json(json!({
            "ok": true,
            "from": result.from.as_str(),
            "to": result.to.as_str(),
            "amount_eth": result.amount_eth,
            "preview": result.preview,
            "txs": result.txs,
        }))
        .into_response(),
        Err(e) => {
            let status =
                StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            err_json(status, e.message(), e.txs())
        }
    }
}

// ---- Live prices (dashboard mark-to-market) ---------------------------------

#[derive(Deserialize)]
struct ChainPricesBody {
    tokens: Vec<String>,
}

/// Batched live pool-price lookup for the dashboard's mark-to-market PnL —
/// one RPC round trip per token, run concurrently. A per-token lookup
/// failure (unknown launch, bad address, RPC error) maps to `null` for that
/// token rather than failing the whole batch, since one bad token shouldn't
/// blank out live PnL for every other open position on the page.
async fn chain_prices(
    State(state): State<AppState>,
    Json(body): Json<ChainPricesBody>,
) -> Response {
    let rpc = execution::pick_rpc(&state.cfg);
    let lookups = body.tokens.into_iter().map(|token| {
        let rpc = rpc.clone();
        let store = state.store.clone();
        async move {
            let price = price_for_token(&store, &rpc, &token).await;
            (token, price)
        }
    });
    let results: HashMap<String, Option<f64>> = futures_util::future::join_all(lookups)
        .await
        .into_iter()
        .collect();
    Json(results).into_response()
}

async fn price_for_token(store: &Store, rpc: &str, token: &str) -> Option<f64> {
    let launch = match store.get_launch(token).await {
        Ok(Some(l)) => l,
        Ok(None) => {
            tracing::debug!(%token, "chain/prices: no launch recorded");
            return None;
        }
        Err(e) => {
            tracing::warn!(?e, %token, "chain/prices: launch lookup failed");
            return None;
        }
    };
    let pool: Address = match launch.pool_address.parse() {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(?e, %token, "chain/prices: bad pool address");
            return None;
        }
    };
    match chain::pool_price_weth_per_token(rpc, pool, launch.weth_is_token0).await {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::debug!(?e, %token, "chain/prices: price read failed");
            None
        }
    }
}

// ---- WebSocket feed ---------------------------------------------------------

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: AppState) {
    let mut rx = state.events.subscribe();
    loop {
        match rx.recv().await {
            Ok(msg) => {
                if socket.send(Message::Text(msg)).await.is_err() {
                    break; // client disconnected
                }
            }
            Err(RecvError::Lagged(n)) => {
                tracing::warn!(
                    skipped = n,
                    "ws client lagged; dropped messages, continuing"
                );
                continue; // recoverable — keep the client
            }
            Err(RecvError::Closed) => break, // sender gone; nothing more to send
        }
    }
}
