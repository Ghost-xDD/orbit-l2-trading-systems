use crate::analytics::{self, DaySummary};
use crate::exec::{SwapperStatus, WalletPool, WalletSlotStatus};
use crate::runtime::RuntimeState;
use crate::store::{PositionRecord, PositionStatus, Store, StoredGlobals};
use crate::types::{
    exit_profile_for_mode, ExitMode, ExitProfile, GlobalDefaults, HopperConfig, HopperSource,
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
    collections::HashMap,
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
    base_feed_healthy: bool,
    armed: bool,
    killed: bool,
    buy_weth: f64,
    ttl_secs: u64,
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
    gas_gwei: Option<f64>,
    ttl_secs: Option<u64>,
    fade_threshold: Option<u32>,
    fade_cooldown_secs: Option<u64>,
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
        Some(pool.swapper_status(state.swapper_v4).await)
    } else {
        Some(SwapperStatus {
            address: state.swapper_v4,
            native_eth: None,
        })
    };
    Json(HealthResponse {
        feed_healthy: snapshot.feed_healthy,
        base_feed_healthy: snapshot.base_feed_healthy,
        armed: snapshot.armed,
        killed: snapshot.killed,
        buy_weth: snapshot.defaults.buy_weth,
        ttl_secs: snapshot.defaults.ttl_secs,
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

async fn list_hoppers(State(state): State<ApiState>) -> Result<Json<Vec<HopperConfig>>, ApiError> {
    let hoppers = state
        .store
        .list_hoppers()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(hoppers))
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

async fn upsert_hopper(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<UpsertHopperRequest>,
) -> Result<Json<HopperConfig>, ApiError> {
    ensure_admin(&state, &headers)?;

    let existing = state
        .store
        .list_hoppers()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|hopper| hopper.address == req.address);

    let defaults = state.runtime.snapshot().defaults.clone();
    let mode = existing.as_ref().map(|h| h.mode).unwrap_or(ExitMode::Scalp);
    let exit = if mode.is_preset() {
        exit_profile_for_mode(mode).map_err(|error| ApiError::bad_request(error.to_string()))?
    } else {
        existing
            .as_ref()
            .map(|h| h.exit.clone())
            .unwrap_or(defaults.exit.clone())
    };

    let now = Utc::now().timestamp();
    let hopper = HopperConfig {
        address: req.address,
        enabled: true,
        buy_weth: existing
            .as_ref()
            .map(|h| h.buy_weth)
            .unwrap_or(defaults.buy_weth),
        gas_gwei: existing.as_ref().and_then(|h| h.gas_gwei),
        mode,
        exit,
        source: HopperSource::Manual,
        last_seen_unix: now,
        last_launch: existing.as_ref().and_then(|h| h.last_launch.clone()),
        chain: existing
            .as_ref()
            .map(|h| h.chain.clone())
            .unwrap_or_else(|| "rh".to_owned()),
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
    }

    Ok(Json(hopper))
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
    Ok(StatusCode::NO_CONTENT)
}

async fn put_hopper(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<String>,
    Json(req): Json<PutHopperRequest>,
) -> Result<Json<HopperConfig>, ApiError> {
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
    let mode = existing.as_ref().map(|h| h.mode).unwrap_or(ExitMode::Scalp);
    let exit = if mode.is_preset() {
        exit_profile_for_mode(mode).map_err(|error| ApiError::bad_request(error.to_string()))?
    } else {
        existing
            .as_ref()
            .map(|hopper| hopper.exit.clone())
            .unwrap_or(defaults.exit.clone())
    };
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
        mode,
        exit,
        source: existing
            .as_ref()
            .map(|hopper| hopper.source)
            .unwrap_or(HopperSource::Manual),
        last_seen_unix: now,
        last_launch: existing
            .as_ref()
            .and_then(|hopper| hopper.last_launch.clone()),
        chain: existing
            .as_ref()
            .map(|hopper| hopper.chain.clone())
            .unwrap_or_else(|| "rh".to_owned()),
    };
    validate_hopper(&hopper)?;

    state
        .store
        .upsert_hopper(&hopper)
        .await
        .map_err(ApiError::internal)?;
    state.runtime.upsert_hopper(hopper.clone());
    Ok(Json(hopper))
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
        .request_manual_flat_all_open()
        .await
        .map_err(ApiError::internal)?;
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
    if let Some(gas_gwei) = req.gas_gwei {
        validate_positive_finite(gas_gwei, "defaults.gas_gwei")?;
        defaults.gas_gwei = gas_gwei;
    }
    if let Some(ttl_secs) = req.ttl_secs {
        if ttl_secs != 86400 && ttl_secs != 259200 {
            return Err(ApiError::bad_request("ttl_secs must be 86400 or 259200"));
        }
        defaults.ttl_secs = ttl_secs;
    }
    if let Some(fade_threshold) = req.fade_threshold {
        defaults.fade_threshold = fade_threshold;
    }
    if let Some(fade_cooldown_secs) = req.fade_cooldown_secs {
        defaults.fade_cooldown_secs = fade_cooldown_secs;
    }
    if let Some(mode) = req.mode {
        if mode.is_preset() {
            defaults.exit = exit_profile_for_mode(mode)
                .map_err(|error| ApiError::bad_request(error.to_string()))?;
        } else if let Some(exit) = req.exit {
            defaults.exit = exit;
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
    validate_positive_finite(defaults.gas_gwei, "defaults.gas_gwei")?;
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
        mode: detect_mode(&globals.defaults.exit),
        defaults: globals.defaults,
    }
}

fn detect_mode(exit: &ExitProfile) -> ExitMode {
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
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
    }

    fn addr(byte: u8) -> Address {
        Address::from([byte; 20])
    }

    #[tokio::test]
    async fn dashboard_routes_serve_index_and_title() {
        let fixture = TestApp::new("").await;

        let index = fixture
            .app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(index.status(), StatusCode::OK);
        let body = to_bytes(index.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("dafc-hopper"));
        assert!(body.contains("copy to fund"));

        let js = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/app.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(js.status(), StatusCode::OK);
        let js_body = to_bytes(js.into_body(), usize::MAX).await.unwrap();
        let js_body = String::from_utf8(js_body.to_vec()).unwrap();
        assert!(js_body.contains("copyAddress"));
        assert!(js_body.contains("native_eth"));
        assert!(js_body.contains("/disarm"));
        assert!(js_body.contains("flatten every open"));

        let css = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/style.css")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(css.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn health_exposes_base_feed_defaults_and_wallet_pool() {
        let fixture = TestApp::new("").await;

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["feed_healthy"], Value::Bool(false));
        assert_eq!(body["base_feed_healthy"], Value::Bool(false));
        assert_eq!(body["buy_weth"], Value::from(0.003));
        assert_eq!(body["ttl_secs"], Value::from(72 * 3600));
        assert!(body["wallet_pool"].is_array());
        assert!(body["swapper"].is_null());
    }

    #[tokio::test]
    async fn events_route_returns_last_fifty_rows() {
        let fixture = TestApp::new("").await;
        for i in 0..40 {
            fixture
                .store
                .append_event("arm", &format!("event-{i:02}"))
                .await
                .unwrap();
        }

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body.len(), 40);
        assert_eq!(body[0]["message"], Value::from("event-39"));
        assert_eq!(body[39]["message"], Value::from("event-00"));
    }

    #[tokio::test]
    async fn paste_hopper_arms_when_requested() {
        let fixture = TestApp::new("").await;

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hoppers")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "address": addr(12),
                            "arm_bot": true,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        assert!(fixture.runtime.snapshot().armed);
        assert!(fixture.runtime.snapshot().hot.contains(&addr(12)));
    }

    #[tokio::test]
    async fn paste_hopper_when_killed_returns_conflict() {
        let fixture = TestApp::new("").await;
        fixture.store.set_killed(true).await.unwrap();
        fixture.runtime.set_killed(true);

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hoppers")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "address": addr(13),
                            "arm_bot": true,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: ErrorResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body.error, "clear kill first");
    }

    #[tokio::test]
    async fn paste_hopper_preserves_arm_now_hoppers() {
        let fixture = TestApp::new("").await;
        let arm_only = addr(41);
        fixture
            .runtime
            .arm_now(arm_only, HopperSource::Rail, Utc::now().timestamp());

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hoppers")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "address": addr(42),
                            "arm_bot": false,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(fixture.runtime.snapshot().hot.contains(&arm_only));
        assert!(fixture.runtime.snapshot().hot.contains(&addr(42)));
    }

    #[tokio::test]
    async fn delete_hopper_preserves_arm_now_hoppers() {
        let fixture = TestApp::new("").await;
        let arm_only = addr(43);
        fixture
            .store
            .upsert_hopper(&HopperConfig {
                address: addr(44),
                enabled: true,
                buy_weth: 0.003,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: HopperSource::Manual,
                last_seen_unix: Utc::now().timestamp(),
                last_launch: None,
                chain: "rh".to_owned(),
            })
            .await
            .unwrap();
        fixture
            .runtime
            .upsert_hopper(fixture.store.list_hoppers().await.unwrap()[0].clone());
        fixture
            .runtime
            .arm_now(arm_only, HopperSource::Rail, Utc::now().timestamp());

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/hoppers/{}", addr(44)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(fixture.runtime.snapshot().hot.contains(&arm_only));
        assert!(!fixture.runtime.snapshot().hot.contains(&addr(44)));
    }

    #[tokio::test]
    async fn put_control_is_not_allowed() {
        let fixture = TestApp::new("").await;

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "armed": true,
                            "killed": true,
                            "defaults": GlobalDefaults::default(),
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn put_defaults_updates_ttl() {
        let fixture = TestApp::new("").await;

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/defaults")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "ttl_secs": 86400,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let defaults = fixture.runtime.snapshot().defaults.clone();
        assert_eq!(defaults.ttl_secs, 86400);
    }

    #[tokio::test]
    async fn post_disarm_clears_armed_without_killing() {
        let fixture = TestApp::new("").await;
        fixture.store.set_armed(true).await.unwrap();
        fixture.runtime.set_armed(true);

        let arm = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/disarm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(arm.status(), StatusCode::NO_CONTENT);
        assert!(!fixture.runtime.snapshot().armed);
        assert!(!fixture.runtime.snapshot().killed);
        assert!(!fixture.store.load_globals().await.unwrap().armed);
    }

    #[tokio::test]
    async fn put_defaults_buy_weth_updates_all_hoppers() {
        let fixture = TestApp::new("").await;
        fixture
            .store
            .upsert_hopper(&HopperConfig {
                address: addr(21),
                enabled: true,
                buy_weth: 0.003,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: crate::types::exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: HopperSource::Manual,
                last_seen_unix: Utc::now().timestamp(),
                last_launch: None,
                chain: "rh".to_owned(),
            })
            .await
            .unwrap();
        fixture
            .runtime
            .reload_from_store(&fixture.store)
            .await
            .unwrap();

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/defaults")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "buy_weth": 0.01,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let hoppers = fixture.store.list_hoppers().await.unwrap();
        assert!((hoppers[0].buy_weth - 0.01).abs() < 1e-12);
        assert!((fixture.runtime.snapshot().hoppers[&addr(21)].buy_weth - 0.01).abs() < 1e-12);
        assert!((fixture.runtime.snapshot().defaults.buy_weth - 0.01).abs() < 1e-12);
    }

    #[tokio::test]
    async fn control_reports_detected_mode() {
        let fixture = TestApp::new("").await;

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/control")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["mode"], Value::from("scalp"));
    }

    #[tokio::test]
    async fn put_hopper_updates_enabled_and_size() {
        let fixture = TestApp::new("").await;
        fixture
            .store
            .upsert_hopper(&HopperConfig {
                address: addr(21),
                enabled: true,
                buy_weth: 0.003,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: HopperSource::Manual,
                last_seen_unix: Utc::now().timestamp(),
                last_launch: None,
                chain: "rh".to_owned(),
            })
            .await
            .unwrap();
        fixture
            .runtime
            .reload_from_store(&fixture.store)
            .await
            .unwrap();

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/hoppers/{}", addr(21)))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "enabled": false,
                            "buy_weth": 0.02,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let hopper = fixture
            .store
            .list_hoppers()
            .await
            .unwrap()
            .into_iter()
            .find(|hopper| hopper.address == addr(21))
            .unwrap();
        assert!(!hopper.enabled);
        assert!((hopper.buy_weth - 0.02).abs() < 1e-12);
        assert!(!fixture.runtime.snapshot().hot_set.is_hot(
            addr(21),
            Utc::now().timestamp(),
            fixture.runtime.snapshot().defaults.ttl_secs,
        ));
    }

    #[tokio::test]
    async fn put_hopper_preserves_arm_now_hoppers() {
        let fixture = TestApp::new("").await;
        let arm_only = addr(31);
        let persisted = addr(32);
        fixture
            .store
            .upsert_hopper(&HopperConfig {
                address: persisted,
                enabled: true,
                buy_weth: 0.003,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: HopperSource::Manual,
                last_seen_unix: Utc::now().timestamp(),
                last_launch: None,
                chain: "rh".to_owned(),
            })
            .await
            .unwrap();
        fixture
            .runtime
            .reload_from_store(&fixture.store)
            .await
            .unwrap();
        fixture
            .runtime
            .arm_now(arm_only, HopperSource::Rail, Utc::now().timestamp());

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/hoppers/{}", persisted))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "enabled": false,
                            "buy_weth": 0.02,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let snap = fixture.runtime.snapshot();
        assert!(snap.hot.contains(&arm_only));
        assert!(!snap.hot.contains(&persisted));
    }
}
