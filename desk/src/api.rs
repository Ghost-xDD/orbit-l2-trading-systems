use crate::analytics::{self, DaySummary};
use crate::exec::{SwapperStatus, WalletPool, WalletSlotStatus};
use crate::runtime::{PointerActivitySet, RuntimeSnapshot, RuntimeState};
use crate::store::{PositionRecord, PositionStatus, Store, StoredGlobals};
use crate::types::{
    desk_default_exit, exit_profile_for_mode, ExitMode, ExitProfile, GlobalDefaults, HopperConfig,
    HopperSource, PointerRole,
};
use alloy::primitives::Address;
use axum::{
    extract::{Path, Query, State},
    http::{header, header::AUTHORIZATION, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, RwLock},
};

const RECENT_POSITIONS_LIMIT: i64 = 20;
const MAX_ANALYTICS_DAYS: usize = 30;

#[derive(Clone)]
pub struct ApiState {
    store: Store,
    runtime: RuntimeState,
    admin_token: String,
    marks: Arc<RwLock<HashMap<Address, f64>>>,
    wallet_pool: Option<Arc<WalletPool>>,
    weth: Address,
    swapper_v4: Address,
}

impl ApiState {
    pub fn new(store: Store, runtime: RuntimeState, admin_token: String) -> Self {
        Self {
            store,
            runtime,
            admin_token,
            marks: Arc::new(RwLock::new(HashMap::new())),
            wallet_pool: None,
            weth: Address::ZERO,
            swapper_v4: Address::ZERO,
        }
    }

    pub fn with_marks(self, marks: Arc<RwLock<HashMap<Address, f64>>>) -> Self {
        Self { marks, ..self }
    }

    pub fn with_wallet_pool(self, wallet_pool: Arc<WalletPool>) -> Self {
        Self {
            wallet_pool: Some(wallet_pool),
            ..self
        }
    }

    pub fn with_fund_targets(self, weth: Address, swapper_v4: Address) -> Self {
        Self {
            weth,
            swapper_v4,
            ..self
        }
    }
}

pub fn router(state: ApiState) -> Router {
    Router::new()
        .route("/", get(dashboard_index))
        .route("/app.js", get(dashboard_js))
        .route("/style.css", get(dashboard_css))
        .route("/health", get(get_health))
        .route("/control", get(get_control))
        .route("/pointers", get(get_pointers).put(put_pointers))
        .route("/hoppers", get(list_hoppers).post(upsert_hopper))
        .route(
            "/hoppers/:addr",
            axum::routing::put(put_hopper).delete(delete_hopper),
        )
        .route("/arm", post(post_arm))
        .route("/disarm", post(post_disarm))
        .route("/kill", post(post_kill))
        .route("/unkill", post(post_unkill))
        .route("/defaults", axum::routing::put(put_defaults))
        .route("/events", get(list_events))
        .route("/positions", get(list_positions))
        .route("/positions/:id/flat", post(flatten_position))
        .route("/analytics/today", get(analytics_today))
        .route("/analytics/days", get(analytics_days))
        .with_state(state)
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn internal(error: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: error.to_string(),
        }
    }

    fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: "missing or invalid bearer token".to_owned(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorResponse {
                error: self.message,
            }),
        )
            .into_response()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct HealthResponse {
    feed_healthy: bool,
    armed: bool,
    killed: bool,
    buy_weth: f64,
    add_weth: f64,
    ttl_secs: u64,
    dump_threshold: u32,
    wallet_pool: Vec<WalletSlotStatus>,
    swapper: Option<SwapperStatus>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct ControlResponse {
    armed: bool,
    killed: bool,
    mode: ExitMode,
    defaults: GlobalDefaults,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct PointersResponse {
    treasury: Address,
    operator: Address,
    helper: Option<Address>,
    candidate: Option<crate::detect::Candidate>,
    activity: PointerActivitySet,
}

#[derive(Debug, Deserialize)]
struct PutPointersRequest {
    role: PointerRole,
    address: Option<Address>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct HopperView {
    address: Address,
    enabled: bool,
    buy_weth: f64,
    source: HopperSource,
    last_seen_unix: i64,
    last_launch: Option<String>,
    venue: Option<String>,
    new_ticker: bool,
    ttl_remaining_secs: i64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct PositionsResponse {
    open: Vec<PositionView>,
    recent: Vec<PositionView>,
}

#[derive(Debug, Deserialize)]
struct UpsertHopperRequest {
    address: Address,
    #[serde(default)]
    arm_bot: bool,
}

#[derive(Debug, Deserialize)]
struct PutDefaultsRequest {
    buy_weth: Option<f64>,
    add_weth: Option<f64>,
    gas_gwei: Option<f64>,
    ttl_secs: Option<u64>,
    dump_threshold: Option<u32>,
    mode: Option<ExitMode>,
    exit: Option<ExitProfile>,
}

#[derive(Debug, Deserialize)]
struct PutHopperRequest {
    enabled: Option<bool>,
    buy_weth: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct PositionView {
    id: i64,
    token: Address,
    sender: Address,
    venue: crate::types::Venue,
    pool_id: String,
    detect_source: crate::types::DetectSource,
    entry_tx: Option<String>,
    entry_price: f64,
    original_tokens: f64,
    remaining_tokens: f64,
    peak_price: f64,
    last_mark_price: f64,
    legs_fired: Vec<bool>,
    opened_at: DateTime<Utc>,
    status: String,
    realized_pnl_eth: f64,
    manual_flat_requested: bool,
    added: bool,
}

#[derive(Debug, Deserialize)]
struct DaysQuery {
    n: Option<usize>,
}

async fn dashboard_index() -> Html<&'static str> {
    Html(include_str!("static/index.html"))
}

async fn dashboard_js() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        include_str!("static/app.js"),
    )
}

async fn dashboard_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("static/style.css"),
    )
}

async fn get_health(State(state): State<ApiState>) -> Json<HealthResponse> {
    let snapshot = state.runtime.snapshot();
    let wallet_pool = match state.wallet_pool.as_ref() {
        Some(pool) => pool.status_with_balances(state.weth).await,
        None => Vec::new(),
    };
    let swapper = if state.swapper_v4.is_zero() {
        None
    } else if let Some(pool) = state.wallet_pool.as_ref() {
        Some(pool.swapper_status(state.swapper_v4, state.weth).await)
    } else {
        Some(SwapperStatus {
            address: state.swapper_v4,
            native_eth: None,
            weth: None,
        })
    };
    Json(HealthResponse {
        feed_healthy: snapshot.feed_healthy,
        armed: snapshot.armed,
        killed: snapshot.killed,
        buy_weth: snapshot.defaults.buy_weth,
        add_weth: snapshot.defaults.add_weth,
        ttl_secs: snapshot.defaults.ttl_secs,
        dump_threshold: snapshot.defaults.dump_threshold,
        wallet_pool,
        swapper,
    })
}

async fn get_control(State(state): State<ApiState>) -> Result<Json<ControlResponse>, ApiError> {
    let globals = state
        .store
        .load_globals()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(control_from_globals(globals)))
}

async fn get_pointers(State(state): State<ApiState>) -> Json<PointersResponse> {
    Json(pointers_response(&state.runtime.snapshot()))
}

async fn list_hoppers(State(state): State<ApiState>) -> Json<Vec<HopperView>> {
    Json(hopper_views(&state.runtime.snapshot()))
}

#[derive(Debug, Serialize)]
struct EventView {
    at: String,
    kind: String,
    message: String,
}

async fn list_events(State(state): State<ApiState>) -> Result<Json<Vec<EventView>>, ApiError> {
    let rows = state
        .store
        .list_events(50)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        rows.into_iter()
            .map(|(at, kind, message)| EventView { at, kind, message })
            .collect(),
    ))
}

async fn put_pointers(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<PutPointersRequest>,
) -> Result<Json<PointersResponse>, ApiError> {
    ensure_admin(&state, &headers)?;
    let mut pointers = state.runtime.snapshot().pointers.clone();
    match req.role {
        PointerRole::Treasury => {
            let address = req
                .address
                .ok_or_else(|| ApiError::bad_request("treasury override needs an address"))?;
            pointers.treasury = address;
        }
        PointerRole::Operator => {
            let address = req
                .address
                .ok_or_else(|| ApiError::bad_request("operator override needs an address"))?;
            pointers.operator = address;
        }
        PointerRole::Helper => {
            pointers.helper = req.address;
        }
    }
    state
        .store
        .save_pointers(&pointers)
        .await
        .map_err(ApiError::internal)?;
    state.runtime.set_pointers(pointers.clone());
    state
        .store
        .append_event(
            "rotate",
            &format!(
                "paste-override {} {}",
                req.role.as_str(),
                req.address
                    .map(|addr| addr.to_string())
                    .unwrap_or_else(|| "none".to_owned())
            ),
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(pointers_response(&state.runtime.snapshot())))
}

async fn upsert_hopper(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<UpsertHopperRequest>,
) -> Result<Json<HopperView>, ApiError> {
    ensure_admin(&state, &headers)?;

    let existing = state
        .store
        .list_hoppers()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|hopper| hopper.address == req.address);

    let defaults = state.runtime.snapshot().defaults.clone();
    let now = Utc::now().timestamp();
    let hopper = HopperConfig {
        address: req.address,
        enabled: true,
        buy_weth: existing
            .as_ref()
            .map(|h| h.buy_weth)
            .unwrap_or(defaults.buy_weth),
        gas_gwei: existing.as_ref().and_then(|h| h.gas_gwei),
        mode: existing
            .as_ref()
            .map(|h| h.mode)
            .unwrap_or(ExitMode::Hybrid),
        exit: existing
            .as_ref()
            .map(|h| h.exit.clone())
            .unwrap_or_else(|| defaults.exit.clone()),
        source: HopperSource::Manual,
        last_seen_unix: now,
        last_launch: existing.as_ref().and_then(|h| h.last_launch.clone()),
    };
    validate_hopper(&hopper)?;

    let killed = state.runtime.snapshot().killed
        || state
            .store
            .load_globals()
            .await
            .map_err(ApiError::internal)?
            .killed;

    state
        .store
        .upsert_hopper(&hopper)
        .await
        .map_err(ApiError::internal)?;
    state.runtime.upsert_hopper(hopper.clone());

    if req.arm_bot {
        if killed {
            return Err(ApiError::conflict("clear kill first"));
        }
        state
            .store
            .set_armed(true)
            .await
            .map_err(ApiError::internal)?;
        state.runtime.set_armed(true);
        state
            .store
            .append_event("arm", &format!("manual arm {}", req.address))
            .await
            .map_err(ApiError::internal)?;
    } else {
        state
            .store
            .append_event("manual", &format!("watch only {}", req.address))
            .await
            .map_err(ApiError::internal)?;
    }

    Ok(Json(hopper_view_from_config(
        &hopper,
        &state.runtime.snapshot(),
        now,
    )))
}

async fn delete_hopper(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<String>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let address = addr
        .parse()
        .map_err(|_| ApiError::bad_request("invalid hopper address"))?;
    state.runtime.force_drop_hopper(address);
    state
        .store
        .delete_hopper(address)
        .await
        .map_err(ApiError::internal)?;
    state
        .store
        .append_event("skip", &format!("force-drop {address}"))
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_hopper(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<String>,
    Json(req): Json<PutHopperRequest>,
) -> Result<Json<HopperView>, ApiError> {
    ensure_admin(&state, &headers)?;
    let address = addr
        .parse()
        .map_err(|_| ApiError::bad_request("invalid hopper address"))?;

    let existing = state
        .store
        .list_hoppers()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|hopper| hopper.address == address);
    let defaults = state.runtime.snapshot().defaults.clone();
    let now = Utc::now().timestamp();
    let hopper = HopperConfig {
        address,
        enabled: req.enabled.unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|hopper| hopper.enabled)
                .unwrap_or(true)
        }),
        buy_weth: req.buy_weth.unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|hopper| hopper.buy_weth)
                .unwrap_or(defaults.buy_weth)
        }),
        gas_gwei: existing.as_ref().and_then(|hopper| hopper.gas_gwei),
        mode: existing
            .as_ref()
            .map(|hopper| hopper.mode)
            .unwrap_or(ExitMode::Hybrid),
        exit: existing
            .as_ref()
            .map(|hopper| hopper.exit.clone())
            .unwrap_or_else(|| defaults.exit.clone()),
        source: existing
            .as_ref()
            .map(|hopper| hopper.source)
            .unwrap_or(HopperSource::Manual),
        last_seen_unix: existing
            .as_ref()
            .map(|hopper| hopper.last_seen_unix)
            .unwrap_or(now),
        last_launch: existing
            .as_ref()
            .and_then(|hopper| hopper.last_launch.clone()),
    };
    validate_hopper(&hopper)?;

    state
        .store
        .upsert_hopper(&hopper)
        .await
        .map_err(ApiError::internal)?;
    state.runtime.upsert_hopper(hopper.clone());
    Ok(Json(hopper_view_from_config(
        &hopper,
        &state.runtime.snapshot(),
        now,
    )))
}

async fn post_arm(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let globals = state
        .store
        .load_globals()
        .await
        .map_err(ApiError::internal)?;
    if globals.killed {
        return Err(ApiError::conflict("clear kill first"));
    }
    state
        .store
        .set_armed(true)
        .await
        .map_err(ApiError::internal)?;
    state.runtime.set_armed(true);
    state
        .store
        .append_event("arm", "operator armed")
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn post_disarm(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state
        .store
        .set_armed(false)
        .await
        .map_err(ApiError::internal)?;
    state.runtime.set_armed(false);
    state
        .store
        .append_event("disarm", "operator disarmed")
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn post_kill(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state
        .store
        .set_killed(true)
        .await
        .map_err(ApiError::internal)?;
    state
        .store
        .set_armed(false)
        .await
        .map_err(ApiError::internal)?;
    state.runtime.set_killed(true);
    state.runtime.set_armed(false);
    state
        .store
        .append_event("kill", "operator kill")
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn post_unkill(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state
        .store
        .set_killed(false)
        .await
        .map_err(ApiError::internal)?;
    state.runtime.set_killed(false);
    state
        .store
        .append_event("unkill", "operator clear kill")
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_defaults(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<PutDefaultsRequest>,
) -> Result<Json<GlobalDefaults>, ApiError> {
    ensure_admin(&state, &headers)?;

    let globals = state
        .store
        .load_globals()
        .await
        .map_err(ApiError::internal)?;
    let mut defaults = globals.defaults;

    if let Some(buy_weth) = req.buy_weth {
        validate_positive_finite(buy_weth, "defaults.buy_weth")?;
        defaults.buy_weth = buy_weth;
    }
    if let Some(add_weth) = req.add_weth {
        validate_positive_finite(add_weth, "defaults.add_weth")?;
        defaults.add_weth = add_weth;
    }
    if let Some(gas_gwei) = req.gas_gwei {
        validate_positive_finite(gas_gwei, "defaults.gas_gwei")?;
        defaults.gas_gwei = gas_gwei;
    }
    if let Some(ttl_secs) = req.ttl_secs {
        if ttl_secs == 0 {
            return Err(ApiError::bad_request("ttl_secs must be > 0"));
        }
        defaults.ttl_secs = ttl_secs;
    }
    if let Some(dump_threshold) = req.dump_threshold {
        if dump_threshold == 0 {
            return Err(ApiError::bad_request("dump_threshold must be > 0"));
        }
        defaults.dump_threshold = dump_threshold;
    }
    if let Some(mode) = req.mode {
        defaults.selected_mode = Some(mode);
        match mode {
            ExitMode::Hybrid => defaults.exit = desk_default_exit(),
            ExitMode::Custom => {
                if let Some(exit) = req.exit {
                    defaults.exit = exit;
                }
            }
            preset if preset.is_preset() => {
                defaults.exit = exit_profile_for_mode(preset)
                    .map_err(|error| ApiError::bad_request(error.to_string()))?;
            }
            _ => {}
        }
    } else if let Some(exit) = req.exit {
        defaults.exit = exit;
    }

    validate_defaults(&defaults)?;

    let updated = StoredGlobals {
        armed: globals.armed,
        killed: globals.killed,
        defaults,
    };
    state
        .store
        .save_globals(&updated)
        .await
        .map_err(ApiError::internal)?;
    if req.buy_weth.is_some() {
        state
            .store
            .set_all_hopper_buy_weth(updated.defaults.buy_weth)
            .await
            .map_err(ApiError::internal)?;
        state
            .runtime
            .set_all_hopper_buy_weth(updated.defaults.buy_weth);
    }
    state.runtime.apply_globals(updated.clone());

    Ok(Json(updated.defaults))
}

async fn list_positions(
    State(state): State<ApiState>,
) -> Result<Json<PositionsResponse>, ApiError> {
    let open = state
        .store
        .list_open_positions()
        .await
        .map_err(ApiError::internal)?;
    let recent = state
        .store
        .list_recent_positions(RECENT_POSITIONS_LIMIT)
        .await
        .map_err(ApiError::internal)?;

    Ok(Json(PositionsResponse {
        open: open.into_iter().map(PositionView::from).collect(),
        recent: recent.into_iter().map(PositionView::from).collect(),
    }))
}

async fn flatten_position(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let Some(position) = state
        .store
        .get_position(id)
        .await
        .map_err(ApiError::internal)?
    else {
        return Err(ApiError::not_found("position not found"));
    };
    if position.status == PositionStatus::Closed {
        return Err(ApiError::conflict("position is already closed"));
    }

    state
        .store
        .request_manual_flat(id)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn analytics_marks(state: &ApiState) -> Result<HashMap<Address, f64>, ApiError> {
    let mut marks = state.marks.read().expect("marks lock poisoned").clone();
    let positions = state
        .store
        .list_open_positions()
        .await
        .map_err(ApiError::internal)?;
    for position in positions {
        marks
            .entry(position.token)
            .or_insert(position.last_mark_price);
    }
    Ok(marks)
}

async fn analytics_today(State(state): State<ApiState>) -> Result<Json<DaySummary>, ApiError> {
    let day = utc_day(Utc::now());
    let marks = analytics_marks(&state).await?;
    let summary = analytics::summary(&state.store, &day, &marks)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(summary))
}

async fn analytics_days(
    State(state): State<ApiState>,
    Query(query): Query<DaysQuery>,
) -> Result<Json<Vec<DaySummary>>, ApiError> {
    let days = query
        .n
        .unwrap_or(MAX_ANALYTICS_DAYS)
        .clamp(1, MAX_ANALYTICS_DAYS);
    let marks = analytics_marks(&state).await?;
    let mut summaries = Vec::with_capacity(days);

    for offset in 0..days {
        let day = utc_day(Utc::now() - Duration::days(offset as i64));
        let summary = analytics::summary(&state.store, &day, &marks)
            .await
            .map_err(ApiError::internal)?;
        summaries.push(summary);
    }

    Ok(Json(summaries))
}

fn ensure_admin(state: &ApiState, headers: &HeaderMap) -> Result<(), ApiError> {
    if state.admin_token.trim().is_empty() {
        tracing::warn!("ADMIN_TOKEN unset; mutating routes are fail-open");
        return Ok(());
    }

    let actual = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let expected = format!("Bearer {}", state.admin_token);
    if actual == Some(expected.as_str()) {
        Ok(())
    } else {
        Err(ApiError::unauthorized())
    }
}

fn validate_positive_finite(value: f64, field: &str) -> Result<(), ApiError> {
    if value.is_finite() && value > 0.0 {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "{field} must be finite and > 0"
        )))
    }
}

fn validate_defaults(defaults: &GlobalDefaults) -> Result<(), ApiError> {
    validate_positive_finite(defaults.buy_weth, "defaults.buy_weth")?;
    validate_positive_finite(defaults.add_weth, "defaults.add_weth")?;
    validate_positive_finite(defaults.gas_gwei, "defaults.gas_gwei")?;
    if defaults.ttl_secs == 0 {
        return Err(ApiError::bad_request("defaults.ttl_secs must be > 0"));
    }
    if defaults.dump_threshold == 0 {
        return Err(ApiError::bad_request("defaults.dump_threshold must be > 0"));
    }
    defaults
        .exit
        .validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))
}

fn validate_hopper(hopper: &HopperConfig) -> Result<(), ApiError> {
    validate_positive_finite(hopper.buy_weth, "hopper.buy_weth")?;
    if let Some(gas_gwei) = hopper.gas_gwei {
        validate_positive_finite(gas_gwei, "hopper.gas_gwei")?;
    }
    hopper
        .exit
        .validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))
}

fn control_from_globals(globals: StoredGlobals) -> ControlResponse {
    ControlResponse {
        armed: globals.armed,
        killed: globals.killed,
        mode: globals
            .defaults
            .selected_mode
            .unwrap_or_else(|| detect_mode(&globals.defaults.exit)),
        defaults: globals.defaults,
    }
}

fn detect_mode(exit: &ExitProfile) -> ExitMode {
    if *exit == desk_default_exit() {
        return ExitMode::Hybrid;
    }
    [
        ExitMode::Scalp,
        ExitMode::Trim,
        ExitMode::Hybrid,
        ExitMode::Runner,
    ]
    .into_iter()
    .find(|mode| {
        exit_profile_for_mode(*mode)
            .map(|profile| profile == *exit)
            .unwrap_or(false)
    })
    .unwrap_or(ExitMode::Custom)
}

fn utc_day(now: DateTime<Utc>) -> String {
    now.date_naive().format("%F").to_string()
}

fn pointers_response(snap: &RuntimeSnapshot) -> PointersResponse {
    PointersResponse {
        treasury: snap.pointers.treasury,
        operator: snap.pointers.operator,
        helper: snap.pointers.helper,
        candidate: snap.pointers.candidate.clone(),
        activity: snap.pointer_activity_set(),
    }
}

fn hopper_views(snap: &RuntimeSnapshot) -> Vec<HopperView> {
    let now = Utc::now().timestamp();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for hopper in snap.hoppers.values() {
        seen.insert(hopper.address);
        out.push(hopper_view_from_config(hopper, snap, now));
    }
    for entry in snap.hot_set.iter() {
        if seen.contains(&entry.address) {
            continue;
        }
        out.push(HopperView {
            address: entry.address,
            enabled: entry.enabled,
            buy_weth: snap.defaults.buy_weth,
            source: entry.source,
            last_seen_unix: entry.last_seen_unix,
            last_launch: None,
            venue: None,
            new_ticker: snap.new_ticker_hoppers.contains(&entry.address),
            ttl_remaining_secs: ttl_remaining(entry.last_seen_unix, snap.defaults.ttl_secs, now),
        });
    }
    out.sort_by_key(|hopper| std::cmp::Reverse(hopper.last_seen_unix));
    out
}

fn hopper_view_from_config(hopper: &HopperConfig, snap: &RuntimeSnapshot, now: i64) -> HopperView {
    HopperView {
        address: hopper.address,
        enabled: hopper.enabled,
        buy_weth: hopper.buy_weth,
        source: hopper.source,
        last_seen_unix: hopper.last_seen_unix,
        last_launch: hopper.last_launch.clone(),
        venue: venue_from_last_launch(hopper.last_launch.as_deref()),
        new_ticker: snap.new_ticker_hoppers.contains(&hopper.address),
        ttl_remaining_secs: ttl_remaining(hopper.last_seen_unix, snap.defaults.ttl_secs, now),
    }
}

fn venue_from_last_launch(last_launch: Option<&str>) -> Option<String> {
    let raw = last_launch?;
    if raw.starts_with("instant") {
        Some("instant".to_owned())
    } else if raw.starts_with("pons_v1") {
        Some("pons_v1".to_owned())
    } else if raw.starts_with("pons_v2") {
        Some("pons_v2".to_owned())
    } else {
        None
    }
}

fn ttl_remaining(last_seen_unix: i64, ttl_secs: u64, now: i64) -> i64 {
    (last_seen_unix + ttl_secs as i64) - now
}

impl From<PositionRecord> for PositionView {
    fn from(position: PositionRecord) -> Self {
        Self {
            id: position.id,
            token: position.token,
            sender: position.sender,
            venue: position.venue,
            pool_id: position.pool_id,
            detect_source: position.detect_source,
            entry_tx: position.entry_tx,
            entry_price: position.entry_price,
            original_tokens: position.original_tokens,
            remaining_tokens: position.remaining_tokens,
            peak_price: position.peak_price,
            last_mark_price: position.last_mark_price,
            legs_fired: position.legs_fired,
            opened_at: position.opened_at,
            status: match position.status {
                PositionStatus::Open => "open".to_owned(),
                PositionStatus::Closed => "closed".to_owned(),
            },
            realized_pnl_eth: position.realized_pnl_eth,
            manual_flat_requested: position.manual_flat_requested,
            added: position.added,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GlobalDefaults, HopperConfig, HopperSource};
    use alloy::primitives::Address;
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
        Router,
    };
    use chrono::Utc;
    use serde_json::Value;
    use tower::ServiceExt;

    struct TestApp {
        store: Store,
        runtime: RuntimeState,
        app: Router,
    }

    impl TestApp {
        async fn new(admin_token: &str) -> Self {
            let store = Store::open_temp().await.unwrap();
            let runtime = RuntimeState::load_from_store(&store).await.unwrap();
            let app = router(ApiState::new(
                store.clone(),
                runtime.clone(),
                admin_token.to_owned(),
            ));
            Self {
                store,
                runtime,
                app,
            }
        }

        async fn oneshot(&self, request: Request<Body>) -> axum::http::Response<Body> {
            self.app.clone().oneshot(request).await.unwrap()
        }
    }

    fn addr(byte: u8) -> Address {
        Address::from([byte; 20])
    }

    fn json_body(value: &serde_json::Value) -> Body {
        Body::from(serde_json::to_vec(value).unwrap())
    }

    fn bearer(token: &str) -> String {
        format!("Bearer {token}")
    }

    #[tokio::test]
    async fn dashboard_routes_serve_desk_hopper_not_dafc() {
        let fixture = TestApp::new("").await;

        let index = fixture
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await;
        assert_eq!(index.status(), StatusCode::OK);
        let body = String::from_utf8(
            to_bytes(index.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(body.contains("desk-hopper"));
        assert!(!body.contains("dafc-hopper"));
        assert!(body.contains("DISARMED"));
        assert!(body.contains("Watch &amp; arm") || body.contains("Watch & arm"));
        assert!(body.contains("treasury"));
        assert!(body.contains("operator"));
        assert!(body.contains("helper"));

        let js = fixture
            .oneshot(
                Request::builder()
                    .uri("/app.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(js.status(), StatusCode::OK);
        let js_body =
            String::from_utf8(to_bytes(js.into_body(), usize::MAX).await.unwrap().to_vec())
                .unwrap();
        assert!(js_body.contains("/disarm"));
        assert!(js_body.contains("/pointers"));
        assert!(js_body.contains("new_ticker"));
        assert!(js_body.contains("FEED DOWN"));
        assert!(js_body.contains("watched, not bought") || js_body.contains("watched-not-bought"));

        let css = fixture
            .oneshot(
                Request::builder()
                    .uri("/style.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(css.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn paste_and_arm_appears_in_hot_set_without_restart() {
        let fixture = TestApp::new("").await;
        let hopper = addr(12);

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hoppers")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "address": hopper,
                        "arm_bot": true,
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);

        let snap = fixture.runtime.snapshot();
        assert!(snap.armed);
        assert!(!snap.killed);
        assert!(snap
            .hot_set
            .is_hot(hopper, Utc::now().timestamp(), snap.defaults.ttl_secs,));
        let listed: Vec<Value> = serde_json::from_slice(
            &to_bytes(
                fixture
                    .oneshot(
                        Request::builder()
                            .uri("/hoppers")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .into_body(),
                usize::MAX,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert!(listed
            .iter()
            .any(|row| { row["address"] == serde_json::to_value(hopper).unwrap() }));
    }

    #[tokio::test]
    async fn paste_watch_only_does_not_arm_bot() {
        let fixture = TestApp::new("").await;
        let hopper = addr(13);

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hoppers")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "address": hopper,
                        "arm_bot": false,
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!fixture.runtime.snapshot().armed);
        assert!(fixture.runtime.snapshot().hot_set.is_hot(
            hopper,
            Utc::now().timestamp(),
            fixture.runtime.snapshot().defaults.ttl_secs,
        ));
    }

    #[tokio::test]
    async fn pointer_paste_override_persists_to_sqlite() {
        let fixture = TestApp::new("").await;
        let next = addr(0x62);

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/pointers")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "role": "treasury",
                        "address": next,
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);

        assert_eq!(fixture.runtime.snapshot().pointers.treasury, next);
        let stored = fixture.store.load_pointers().await.unwrap().unwrap();
        assert_eq!(stored.treasury, next);

        let helper_clear = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/pointers")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "role": "helper",
                        "address": null,
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(helper_clear.status(), StatusCode::OK);
        assert!(fixture.runtime.snapshot().pointers.helper.is_none());
        assert!(fixture
            .store
            .load_pointers()
            .await
            .unwrap()
            .unwrap()
            .helper
            .is_none());
    }

    #[tokio::test]
    async fn post_kill_sets_runtime_killed() {
        let fixture = TestApp::new("").await;
        fixture.store.set_armed(true).await.unwrap();
        fixture.runtime.set_armed(true);

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/kill")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let snap = fixture.runtime.snapshot();
        assert!(snap.killed);
        assert!(!snap.armed);
        let globals = fixture.store.load_globals().await.unwrap();
        assert!(globals.killed);
        assert!(!globals.armed);
    }

    #[tokio::test]
    async fn force_drop_removes_hopper_from_hot_set() {
        let fixture = TestApp::new("").await;
        let hopper = addr(44);
        fixture
            .store
            .upsert_hopper(&HopperConfig {
                address: hopper,
                enabled: true,
                buy_weth: 0.003,
                gas_gwei: None,
                mode: crate::types::ExitMode::Hybrid,
                exit: crate::types::desk_default_exit(),
                source: HopperSource::Manual,
                last_seen_unix: Utc::now().timestamp(),
                last_launch: None,
            })
            .await
            .unwrap();
        fixture
            .runtime
            .upsert_hopper(fixture.store.list_hoppers().await.unwrap()[0].clone());

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/hoppers/{hopper}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(!fixture.runtime.snapshot().hot_set.is_hot(
            hopper,
            Utc::now().timestamp(),
            fixture.runtime.snapshot().defaults.ttl_secs,
        ));
        assert!(fixture
            .store
            .list_hoppers()
            .await
            .unwrap()
            .iter()
            .all(|row| row.address != hopper));
    }

    #[tokio::test]
    async fn dump_threshold_is_editable() {
        let fixture = TestApp::new("").await;
        assert_eq!(fixture.runtime.snapshot().defaults.dump_threshold, 3);

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/defaults")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "dump_threshold": 5,
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(fixture.runtime.snapshot().defaults.dump_threshold, 5);
        assert_eq!(
            fixture
                .store
                .load_globals()
                .await
                .unwrap()
                .defaults
                .dump_threshold,
            5
        );
    }

    #[tokio::test]
    async fn custom_exit_put_persists_and_control_mode_is_custom() {
        let fixture = TestApp::new("").await;
        let mut exit = crate::types::exit_profile_for_mode(crate::types::ExitMode::Runner).unwrap();
        exit.max_hold_secs = Some(40 * 60);

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/defaults")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "mode": "custom",
                        "exit": serde_json::to_value(&exit).unwrap(),
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(fixture.runtime.snapshot().defaults.exit, exit);
        assert_eq!(
            fixture.store.load_globals().await.unwrap().defaults.exit,
            exit
        );

        let control = fixture
            .oneshot(
                Request::builder()
                    .uri("/control")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        let body: Value =
            serde_json::from_slice(&to_bytes(control.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["mode"], "custom");
        assert_eq!(body["defaults"]["exit"]["max_hold_secs"], 2400);
    }

    #[tokio::test]
    async fn custom_unmodified_runner_clone_stays_custom() {
        let fixture = TestApp::new("").await;
        let runner = crate::types::exit_profile_for_mode(crate::types::ExitMode::Runner).unwrap();

        let named = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/defaults")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "mode": "runner" })))
                    .unwrap(),
            )
            .await;
        assert_eq!(named.status(), StatusCode::OK);

        let cloned = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/defaults")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "mode": "custom",
                        "exit": serde_json::to_value(&runner).unwrap(),
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(cloned.status(), StatusCode::OK);

        let control = fixture
            .oneshot(
                Request::builder()
                    .uri("/control")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        let body: Value =
            serde_json::from_slice(&to_bytes(control.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["mode"], "custom");
        assert_eq!(
            fixture.store.load_globals().await.unwrap().defaults.exit,
            runner
        );
        assert_eq!(fixture.runtime.snapshot().defaults.exit, runner);
    }

    #[tokio::test]
    async fn custom_mode_without_exit_does_not_leave_hybrid() {
        let fixture = TestApp::new("").await;
        let hybrid = crate::types::desk_default_exit();
        assert_eq!(fixture.runtime.snapshot().defaults.exit, hybrid);

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/defaults")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "mode": "custom" })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(fixture.runtime.snapshot().defaults.exit, hybrid);

        let control = fixture
            .oneshot(
                Request::builder()
                    .uri("/control")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        let body: Value =
            serde_json::from_slice(&to_bytes(control.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["mode"], "custom");
    }

    #[tokio::test]
    async fn custom_exit_sell_sum_over_100_is_400() {
        let fixture = TestApp::new("").await;
        let response = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/defaults")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "mode": "custom",
                        "exit": {
                            "tp_legs": [
                                {"sell_pct": 70.0, "trigger_pct": 18.0},
                                {"sell_pct": 40.0, "trigger_pct": 50.0}
                            ],
                            "trailing_enabled": true,
                            "trail_pct": 25.0,
                            "max_hold_secs": 3600,
                            "hard_stop_pct": 35.0,
                            "tp1_timeout_secs": null
                        }
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            fixture.runtime.snapshot().defaults.exit,
            crate::types::desk_default_exit()
        );
    }

    #[tokio::test]
    async fn mutating_routes_require_admin_token() {
        let fixture = TestApp::new("secret").await;

        let denied = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/arm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

        let allowed = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/arm")
                    .header("authorization", bearer("secret"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(allowed.status(), StatusCode::NO_CONTENT);
        assert!(fixture.runtime.snapshot().armed);
    }

    #[tokio::test]
    async fn control_defaults_include_add_size_ttl_and_hybrid() {
        let fixture = TestApp::new("").await;
        let response = fixture
            .oneshot(
                Request::builder()
                    .uri("/control")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["armed"], Value::Bool(false));
        assert_eq!(body["killed"], Value::Bool(false));
        assert_eq!(body["defaults"]["ttl_secs"], Value::from(12 * 3600));
        assert!((body["defaults"]["add_weth"].as_f64().unwrap() - 0.003).abs() < 1e-12);
        assert_eq!(body["defaults"]["dump_threshold"], Value::from(3));
        let _ = GlobalDefaults::default();
    }

    fn seed_live_pointers() -> crate::detect::PointerState {
        crate::detect::PointerState {
            treasury: "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
                .parse()
                .unwrap(),
            operator: "0x62A89722B96991a8cE3cF98d877aBbCcc24208E7"
                .parse()
                .unwrap(),
            helper: Some(
                "0xAC166bAf1c8b6370bcfC236778F5796B72cb7968"
                    .parse()
                    .unwrap(),
            ),
            candidate: None,
        }
    }

    fn feed_native(from: Address, to: Address, wei: u128, unix: u64, n: u8) -> crate::feed::FeedTx {
        crate::feed::FeedTx {
            tx_hash: alloy::primitives::B256::from([n; 32]),
            from,
            to: Some(to),
            input: alloy::primitives::Bytes::new(),
            value: alloy::primitives::U256::from(wei),
            timestamp: Some(unix),
        }
    }

    fn encode_size_shooters(target: Address) -> Vec<u8> {
        let mut tail = vec![0u8; 32 * 6];
        tail[31] = 0x40;
        tail[63] = 0x80;
        tail[95] = 0x01;
        tail[108..128].copy_from_slice(target.as_slice());
        tail[159] = 0x01;
        tail[191] = 0x01;
        let mut input = vec![0xea, 0x5e, 0xf1, 0x89];
        input.extend(tail);
        input
    }

    async fn get_json(fixture: &TestApp, uri: &str) -> Value {
        let response = fixture
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn pointer_snapshot_includes_last_smash_size_and_hopper_fund() {
        let fixture = TestApp::new("").await;
        let pointers = seed_live_pointers();
        fixture.store.save_pointers(&pointers).await.unwrap();
        fixture.runtime.set_pointers(pointers.clone());

        let smash_unix = 1_700_000_100u64;
        let fund_unix = 1_700_000_200u64;
        let size_unix = 1_700_000_300u64;
        let hopper = addr(0x40);
        let shooter = addr(0xfa);

        let mut dump = crate::detect::DumpTracker::new(3);
        let cfg = crate::watcher::WatcherConfig::default();
        crate::watcher::handle_feed_tx(
            &feed_native(
                pointers.treasury,
                addr(0x11),
                34_444_900_000_000_000_000,
                smash_unix,
                1,
            ),
            &fixture.runtime,
            &mut dump,
            &cfg,
            crate::types::DetectSource::Feed,
        );
        crate::watcher::handle_feed_tx(
            &feed_native(
                pointers.operator,
                hopper,
                778_000_000_000_000_000,
                fund_unix,
                2,
            ),
            &fixture.runtime,
            &mut dump,
            &cfg,
            crate::types::DetectSource::Feed,
        );
        crate::watcher::handle_feed_tx(
            &crate::feed::FeedTx {
                tx_hash: alloy::primitives::B256::from([3; 32]),
                from: pointers.operator,
                to: pointers.helper,
                input: alloy::primitives::Bytes::from(encode_size_shooters(shooter)),
                value: alloy::primitives::U256::ZERO,
                timestamp: Some(size_unix),
            },
            &fixture.runtime,
            &mut dump,
            &cfg,
            crate::types::DetectSource::Feed,
        );

        let body = get_json(&fixture, "/pointers").await;
        assert_eq!(
            body["activity"]["treasury"]["last_smash_unix"],
            Value::from(smash_unix)
        );
        assert_eq!(
            body["activity"]["operator"]["last_hopper_fund_unix"],
            Value::from(fund_unix)
        );
        assert_eq!(
            body["activity"]["helper"]["last_ea5ef189_unix"],
            Value::from(size_unix)
        );
        assert_eq!(
            body["activity"]["operator"]["last_ea5ef189_unix"],
            Value::from(size_unix)
        );
        assert!(body["activity"]["treasury"]["last_ea5ef189_unix"].is_null());
        assert!(body["activity"]["helper"]["last_smash_unix"].is_null());
        assert!(body["helper"].is_string());
    }

    #[tokio::test]
    async fn helper_none_still_returns_pointer_activity() {
        let fixture = TestApp::new("").await;
        let response = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/pointers")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "role": "helper",
                        "address": null,
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(body["helper"].is_null());
        assert!(
            body["activity"].is_object(),
            "helper none still exposes activity"
        );
        assert!(body["activity"]["helper"].is_object());
        assert!(body["activity"]["helper"]["last_smash_unix"].is_null());
        assert!(body["activity"]["helper"]["last_ea5ef189_unix"].is_null());
        assert!(body["activity"]["helper"]["last_hopper_fund_unix"].is_null());
    }

    #[tokio::test]
    async fn hopper_size_override_writes_buy_weth() {
        let fixture = TestApp::new("").await;
        let hopper = addr(0x51);
        let created = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hoppers")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "address": hopper,
                        "arm_bot": false,
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(created.status(), StatusCode::OK);

        let updated = fixture
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/hoppers/{hopper}"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "buy_weth": 0.007,
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(updated.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(updated.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!((body["buy_weth"].as_f64().unwrap() - 0.007).abs() < 1e-12);

        let listed = get_json(&fixture, "/hoppers").await;
        let row = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["address"] == serde_json::to_value(hopper).unwrap())
            .expect("hopper row");
        assert!((row["buy_weth"].as_f64().unwrap() - 0.007).abs() < 1e-12);
        assert!((fixture.runtime.snapshot().hoppers[&hopper].buy_weth - 0.007).abs() < 1e-12);
    }

    #[tokio::test]
    async fn dashboard_wires_pointer_activity_hopper_size_and_recent() {
        let fixture = TestApp::new("").await;

        let index = fixture
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await;
        let html = String::from_utf8(
            to_bytes(index.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("last smash"));
        assert!(html.contains("0xea5ef189"));
        assert!(html.contains("last hopper fund"));
        assert!(html.contains(">Size</th>") || html.contains(">Size</TH>"));
        assert!(html.contains("recent-positions") || html.contains("Recent positions"));

        let js = fixture
            .oneshot(
                Request::builder()
                    .uri("/app.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        let js_body =
            String::from_utf8(to_bytes(js.into_body(), usize::MAX).await.unwrap().to_vec())
                .unwrap();
        assert!(js_body.contains("last_smash_unix"));
        assert!(js_body.contains("last_ea5ef189_unix"));
        assert!(js_body.contains("last_hopper_fund_unix"));
        assert!(js_body.contains("hopper-size"));
        assert!(js_body.contains("buy_weth"));
        assert!(js_body.contains("data.recent") || js_body.contains("recent"));
        assert!(js_body.contains("Flatten"));
        assert!(js_body.contains("health?.swapper") || js_body.contains("health.swapper"));
        assert!(js_body.contains("native_eth"));
        assert!(js_body.contains("data-copy"));
        assert!(js_body.contains("fmtBal"));
        assert!(js_body.contains("fmtWeth"));
        assert!(js_body.contains("swapper-chip"));
        assert!(html.contains("id=\"custom-exit\"") || html.contains("id='custom-exit'"));
        assert!(js_body.contains("mode: \"custom\"") || js_body.contains("mode: 'custom'"));
        assert!(js_body.contains("readCustomExit") && js_body.contains("fillCustomExit"));
        assert!(js_body.contains("showCustomExit"));
        assert!(js_body.contains("contains(document.activeElement)"));
        assert!(js_body.contains("max_hold_secs"));
        assert!(js_body.contains("/ 60") || js_body.contains("/60"));
        assert!(js_body.contains("customSaveQueue"));
    }
}
