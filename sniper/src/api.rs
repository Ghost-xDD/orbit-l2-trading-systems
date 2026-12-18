use crate::analytics::{self, DaySummary};
use crate::runtime::RuntimeState;
use crate::store::{PositionRecord, PositionStatus, Store, StoredGlobals, WalletRecord};
use crate::types::{GlobalDefaults, HopperRow, HubConfig, SenderConfig};
use crate::wallet::WalletPool;
use alloy::primitives::Address;
use axum::{
    extract::{Path, Query, State},
    http::{header, header::AUTHORIZATION, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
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
    pool: Option<Arc<WalletPool>>,
}

impl ApiState {
    pub fn new(store: Store, runtime: RuntimeState, admin_token: String) -> Self {
        Self {
            store,
            runtime,
            admin_token,
            marks: Arc::new(RwLock::new(HashMap::new())),
            pool: None,
        }
    }

    pub fn with_marks(self, marks: Arc<RwLock<HashMap<Address, f64>>>) -> Self {
        Self { marks, ..self }
    }

    pub fn with_pool(self, pool: Arc<WalletPool>) -> Self {
        Self {
            pool: Some(pool),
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
        .route("/control", get(get_control).put(put_control))
        .route("/hubs", get(list_hubs))
        .route("/hubs/:addr", axum::routing::put(put_hub))
        .route("/wallets", get(list_wallets))
        .route("/wallets/:addr", axum::routing::put(put_wallet))
        .route("/senders", get(list_senders).post(upsert_sender))
        .route("/senders/:addr", delete(delete_sender))
        .route("/hoppers", get(list_hoppers))
        .route("/hoppers/:addr", delete(delete_hopper))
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

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct HealthResponse {
    feed_healthy: bool,
    armed: bool,
    killed: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct ControlResponse {
    armed: bool,
    killed: bool,
    defaults: GlobalDefaults,
    #[serde(default = "default_auto_arm_from_drips")]
    auto_arm_from_drips: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct PositionsResponse {
    open: Vec<PositionView>,
    recent: Vec<PositionView>,
}

#[derive(Debug, Deserialize)]
struct UpsertSenderRequest {
    address: Address,
    enabled: bool,
    buy_weth: f64,
    gas_gwei: Option<f64>,
    mode: Option<crate::types::ExitMode>,
    exit: crate::types::ExitProfile,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct PositionView {
    id: i64,
    token: Address,
    sender: Address,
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
    #[serde(default)]
    exit_reason: Option<String>,
    #[serde(default)]
    exit_tx: Option<String>,
    #[serde(default)]
    last_fill_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DaysQuery {
    n: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct ToggleRequest {
    enabled: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct WalletView {
    address: Address,
    enabled: bool,
    label: String,
    eth: f64,
    status: String,
    role: String,
    swapper: Option<Address>,
    swapper_eth: Option<f64>,
    swapper_label: Option<String>,
}

fn default_auto_arm_from_drips() -> bool {
    GlobalDefaults::auto_arm_from_drips_default()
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
    Json(HealthResponse {
        feed_healthy: snapshot.feed_healthy,
        armed: snapshot.armed,
        killed: snapshot.killed,
    })
}

async fn list_wallets(State(state): State<ApiState>) -> Result<Json<Vec<WalletView>>, ApiError> {
    if let Some(pool) = &state.pool {
        pool.refresh_balances().await;
    }
    let wallets = state
        .store
        .list_wallets()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        wallets
            .into_iter()
            .map(|wallet| wallet_view(&wallet, state.pool.as_ref()))
            .collect(),
    ))
}

async fn put_wallet(
    State(state): State<ApiState>,
    Path(addr): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ToggleRequest>,
) -> Result<Json<WalletView>, ApiError> {
    ensure_admin(&state, &headers)?;
    let address = addr
        .parse()
        .map_err(|_| ApiError::bad_request("invalid wallet address"))?;
    if !state
        .store
        .set_wallet_enabled(address, req.enabled)
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found("wallet not found"));
    }
    if let Some(pool) = &state.pool {
        pool.set_enabled(address, req.enabled);
    }
    let wallet = state
        .store
        .list_wallets()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|wallet| wallet.address == address)
        .ok_or_else(|| ApiError::not_found("wallet not found"))?;
    Ok(Json(wallet_view(&wallet, state.pool.as_ref())))
}

async fn get_control(State(state): State<ApiState>) -> Result<Json<ControlResponse>, ApiError> {
    let globals = state
        .store
        .load_globals()
        .await
        .map_err(ApiError::internal)?;
    let auto_arm_from_drips = state
        .store
        .auto_arm_from_drips()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(control_from_globals(globals, auto_arm_from_drips)))
}

async fn put_control(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<ControlResponse>,
) -> Result<Json<ControlResponse>, ApiError> {
    ensure_admin(&state, &headers)?;
    validate_defaults(&req.defaults)?;

    let globals = StoredGlobals {
        armed: req.armed,
        killed: req.killed,
        defaults: req.defaults,
    };
    state
        .store
        .save_globals(&globals)
        .await
        .map_err(ApiError::internal)?;
    if req.killed {
        state
            .store
            .request_manual_flat_all_open()
            .await
            .map_err(ApiError::internal)?;
    }
    state
        .store
        .set_auto_arm_from_drips(req.auto_arm_from_drips)
        .await
        .map_err(ApiError::internal)?;
    state
        .runtime
        .reload_from_store(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(control_from_globals(globals, req.auto_arm_from_drips)))
}

async fn list_senders(State(state): State<ApiState>) -> Result<Json<Vec<SenderConfig>>, ApiError> {
    let senders = state
        .store
        .list_senders()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(senders))
}

async fn list_hubs(State(state): State<ApiState>) -> Result<Json<Vec<HubConfig>>, ApiError> {
    let hubs = state.store.list_hubs().await.map_err(ApiError::internal)?;
    Ok(Json(hubs))
}

async fn put_hub(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<String>,
    Json(req): Json<ToggleRequest>,
) -> Result<Json<HubConfig>, ApiError> {
    ensure_admin(&state, &headers)?;
    let address: Address = addr
        .parse()
        .map_err(|_| ApiError::bad_request("invalid hub address"))?;
    let existing = state
        .store
        .list_hubs()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|hub| hub.address == address)
        .ok_or_else(|| ApiError::not_found("hub not found"))?;
    let updated = HubConfig {
        enabled: req.enabled,
        ..existing
    };
    state
        .store
        .upsert_hub(&updated)
        .await
        .map_err(ApiError::internal)?;
    state
        .runtime
        .reload_from_store(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(updated))
}

async fn list_hoppers(State(state): State<ApiState>) -> Result<Json<Vec<HopperRow>>, ApiError> {
    let hoppers = state
        .store
        .list_hoppers()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(hoppers))
}

async fn delete_hopper(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<String>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let address: Address = addr
        .parse()
        .map_err(|_| ApiError::bad_request("invalid hopper address"))?;
    state
        .store
        .delete_hopper(address)
        .await
        .map_err(ApiError::internal)?;
    state
        .runtime
        .reload_from_store(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, Default)]
struct EventsQuery {
    kind: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct EventView {
    at: String,
    kind: String,
    message: String,
}

async fn list_events(
    State(state): State<ApiState>,
    Query(query): Query<EventsQuery>,
) -> Result<Json<Vec<EventView>>, ApiError> {
    let rows = state
        .store
        .list_events_filtered(query.kind.as_deref(), 40)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        rows.into_iter()
            .map(|(at, kind, message)| EventView { at, kind, message })
            .collect(),
    ))
}

async fn upsert_sender(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<UpsertSenderRequest>,
) -> Result<Json<SenderConfig>, ApiError> {
    ensure_admin(&state, &headers)?;
    let existing = state
        .store
        .list_senders()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|sender| sender.address == req.address);
    let mode = req.mode.unwrap_or_else(|| {
        existing
            .as_ref()
            .map(|sender| sender.mode)
            .unwrap_or(crate::types::ExitMode::Hybrid)
    });
    let exit = if mode.is_preset() {
        crate::types::exit_profile_for_mode(mode)
            .map_err(|error| ApiError::bad_request(error.to_string()))?
    } else {
        req.exit
    };
    let source = existing
        .as_ref()
        .map(|sender| sender.source)
        .unwrap_or(crate::types::SenderSource::Manual);
    let sender = SenderConfig {
        address: req.address,
        enabled: req.enabled,
        buy_weth: req.buy_weth,
        gas_gwei: req.gas_gwei,
        mode,
        exit,
        source,
        drip_from: existing.as_ref().and_then(|sender| sender.drip_from),
        drip_eth: existing.as_ref().and_then(|sender| sender.drip_eth),
        last_event: existing
            .as_ref()
            .and_then(|sender| sender.last_event.clone()),
        armed_at: existing.as_ref().and_then(|sender| sender.armed_at),
    };
    validate_sender(&sender)?;

    state
        .store
        .upsert_sender(&sender)
        .await
        .map_err(ApiError::internal)?;
    state
        .runtime
        .reload_from_store(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(sender))
}

async fn delete_sender(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<String>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let address = addr
        .parse()
        .map_err(|_| ApiError::bad_request("invalid sender address"))?;
    state
        .store
        .delete_sender(address)
        .await
        .map_err(ApiError::internal)?;
    state
        .runtime
        .reload_from_store(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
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
    let mut ids: Vec<i64> = open
        .iter()
        .map(|position| position.id)
        .chain(recent.iter().map(|position| position.id))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let fills = state
        .store
        .last_sell_fills(&ids)
        .await
        .map_err(ApiError::internal)?;

    Ok(Json(PositionsResponse {
        open: open
            .into_iter()
            .map(|position| position_view(position, &fills))
            .collect(),
        recent: recent
            .into_iter()
            .map(|position| position_view(position, &fills))
            .collect(),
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

fn validate_sender(sender: &SenderConfig) -> Result<(), ApiError> {
    validate_positive_finite(sender.buy_weth, "sender.buy_weth")?;
    if let Some(gas_gwei) = sender.gas_gwei {
        validate_positive_finite(gas_gwei, "sender.gas_gwei")?;
    }
    sender
        .exit
        .validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))
}

fn control_from_globals(globals: StoredGlobals, auto_arm_from_drips: bool) -> ControlResponse {
    ControlResponse {
        armed: globals.armed,
        killed: globals.killed,
        defaults: globals.defaults,
        auto_arm_from_drips,
    }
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
            exit_reason: None,
            exit_tx: None,
            last_fill_at: None,
        }
    }
}

fn wei_to_eth(value: Option<alloy::primitives::U256>) -> f64 {
    value
        .and_then(|wei| wei.to_string().parse::<f64>().ok())
        .unwrap_or(0.0)
        / 1e18
}

fn wallet_view(wallet: &WalletRecord, pool: Option<&Arc<WalletPool>>) -> WalletView {
    let slot = pool.and_then(|pool| pool.slot_for(wallet.address));
    let status = if !wallet.enabled {
        "off"
    } else if slot.is_some_and(|slot| slot.nonce.stuck().is_some()) {
        "stuck"
    } else {
        "ready"
    };
    let count = pool.map(|pool| pool.slots.len()).unwrap_or(1);
    let index = pool
        .and_then(|pool| {
            pool.slots
                .iter()
                .position(|slot| slot.wallet.address == wallet.address)
        })
        .unwrap_or(0);
    WalletView {
        address: wallet.address,
        enabled: wallet.enabled,
        label: wallet.label.clone(),
        eth: wei_to_eth(pool.and_then(|pool| pool.hot_balance_wei(wallet.address))),
        status: status.to_owned(),
        role: "hot".to_owned(),
        swapper: slot.map(|slot| slot.swapper),
        swapper_eth: slot.map(|_| wei_to_eth(pool.and_then(|pool| pool.balance_wei(wallet.address)))),
        swapper_label: slot.map(|_| crate::wallet::swapper_label(index, count.max(1))),
    }
}

fn position_view(
    position: PositionRecord,
    fills: &HashMap<i64, (Option<String>, Option<String>, String)>,
) -> PositionView {
    let mut view = PositionView::from(position);
    if let Some((reason, tx, at)) = fills.get(&view.id) {
        view.exit_reason = reason.clone();
        view.exit_tx = tx.clone();
        view.last_fill_at = Some(at.clone());
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{FillSide, NewFill, NewPosition, StoredGlobals};
    use crate::types::{
        default_exit_profile, exit_profile_for_mode, DetectSource, ExitMode, SenderSource,
    };
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use chrono::TimeZone;
    use serde::de::DeserializeOwned;
    use tempfile::NamedTempFile;
    use tower::ServiceExt;

    struct TestApp {
        _db: NamedTempFile,
        store: Store,
        runtime: RuntimeState,
        app: Router,
    }

    impl TestApp {
        async fn new(admin_token: &str) -> Self {
            let db = NamedTempFile::new().unwrap();
            let url = format!("sqlite://{}", db.path().display());
            let store = Store::connect(&url).await.unwrap();
            store.sync_desk_hubs().await.unwrap();
            store
                .save_globals(&StoredGlobals {
                    armed: true,
                    killed: false,
                    defaults: GlobalDefaults::default(),
                })
                .await
                .unwrap();
            let runtime = RuntimeState::load_from_store(&store).await.unwrap();
            let app = router(ApiState::new(
                store.clone(),
                runtime.clone(),
                admin_token.to_owned(),
            ));
            Self {
                _db: db,
                store,
                runtime,
                app,
            }
        }
    }

    fn addr(byte: u8) -> Address {
        Address::from([byte; 20])
    }

    fn sender(byte: u8) -> SenderConfig {
        SenderConfig {
            address: addr(byte),
            enabled: true,
            buy_weth: 0.25,
            gas_gwei: Some(0.5),
            mode: crate::types::ExitMode::Custom,
            exit: default_exit_profile(),
            source: SenderSource::Manual,
            drip_from: None,
            drip_eth: None,
            last_event: None,
            armed_at: None,
        }
    }

    fn position(seed: u8, status: PositionStatus) -> NewPosition {
        NewPosition {
            token: addr(seed),
            sender: addr(seed + 1),
            pool_id: format!("pool-{seed}"),
            pool_key_json: "{}".to_owned(),
            detect_source: DetectSource::Feed,
            entry_tx: Some(format!("0x{:064x}", seed as u64)),
            entry_price: 1.0,
            original_tokens: 10.0,
            remaining_tokens: if status == PositionStatus::Open {
                10.0
            } else {
                0.0
            },
            peak_price: 1.2,
            last_mark_price: 1.0,
            exit: default_exit_profile(),
            legs_fired: vec![false, false],
            opened_at: Utc
                .with_ymd_and_hms(2026, 8, seed as u32, 12, 0, 0)
                .unwrap(),
            status,
            realized_pnl_eth: if status == PositionStatus::Closed {
                0.5
            } else {
                0.0
            },
            manual_flat_requested: false,
        }
    }

    async fn json<T: DeserializeOwned>(response: Response) -> T {
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn post_sender_json(app: Router, payload: serde_json::Value) -> axum::response::Response {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/senders")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn dashboard_static_routes_serve_embedded_assets() {
        let fixture = TestApp::new("").await;

        let index = fixture
            .app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(index.status(), StatusCode::OK);
        let bytes = to_bytes(index.into_body(), usize::MAX).await.unwrap();
        let html = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(html.contains("instant-sniper"));
        assert!(html.contains("/app.js"));
        assert!(html.contains("id=\"unkill\""));
        assert!(html.contains("id=\"sender-mode\""));
        assert!(html.contains("<th>Mode</th>"));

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
        assert!(js
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("javascript"));
        let js_bytes = to_bytes(js.into_body(), usize::MAX).await.unwrap();
        let javascript = String::from_utf8(js_bytes.to_vec()).unwrap();
        assert!(javascript.contains("saveControl({ killed: false, armed: false })"));
        assert!(javascript.contains("flatten every open"));
        assert!(javascript.contains("changeSenderMode"));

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

    #[test]
    fn dashboard_html_has_desk_strip() {
        assert!(include_str!("static/index.html").contains("id=\"desk-strip\""));
        assert!(include_str!("static/index.html").contains("id=\"status-word\""));
        assert!(include_str!("static/index.html").contains("id=\"paste-sender\""));
        assert!(include_str!("static/index.html").contains("id=\"event-log\""));
    }

    #[tokio::test]
    async fn health_and_control_reflect_runtime_state() {
        let fixture = TestApp::new("").await;
        fixture.runtime.set_feed_healthy(true);

        let health = fixture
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
        assert_eq!(health.status(), StatusCode::OK);
        assert_eq!(
            json::<HealthResponse>(health).await,
            HealthResponse {
                feed_healthy: true,
                armed: true,
                killed: false,
            }
        );

        let control = fixture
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
        assert_eq!(control.status(), StatusCode::OK);
        let body = json::<ControlResponse>(control).await;
        assert!(body.armed);
        assert!(!body.killed);
        assert_eq!(body.defaults, GlobalDefaults::default());
        assert!(body.auto_arm_from_drips);
    }

    #[tokio::test]
    async fn put_control_requires_bearer_when_configured() {
        let fixture = TestApp::new("secret").await;
        let payload = ControlResponse {
            armed: false,
            killed: true,
            defaults: GlobalDefaults {
                buy_weth: 0.4,
                gas_gwei: 0.8,
                exit: default_exit_profile(),
            },
            auto_arm_from_drips: true,
        };

        let unauthorized = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let authorized = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control")
                    .header("authorization", "Bearer secret")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(authorized.status(), StatusCode::OK);
        assert_eq!(json::<ControlResponse>(authorized).await, payload);

        let globals = fixture.store.load_globals().await.unwrap();
        assert!(!globals.armed);
        assert!(globals.killed);
        assert_eq!(globals.defaults.buy_weth, 0.4);

        let snapshot = fixture.runtime.snapshot();
        assert!(!snapshot.armed);
        assert!(snapshot.killed);
        assert_eq!(snapshot.defaults.gas_gwei, 0.8);
    }

    #[tokio::test]
    async fn putting_killed_flats_every_open_position() {
        let fixture = TestApp::new("").await;
        let open_id = fixture
            .store
            .insert_position(&position(8, PositionStatus::Open))
            .await
            .unwrap();
        let closed_id = fixture
            .store
            .insert_position(&position(9, PositionStatus::Closed))
            .await
            .unwrap();

        let payload = ControlResponse {
            armed: false,
            killed: true,
            defaults: GlobalDefaults::default(),
            auto_arm_from_drips: true,
        };
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            fixture
                .store
                .get_position(open_id)
                .await
                .unwrap()
                .unwrap()
                .manual_flat_requested
        );
        assert!(
            !fixture
                .store
                .get_position(closed_id)
                .await
                .unwrap()
                .unwrap()
                .manual_flat_requested
        );
    }

    #[tokio::test]
    async fn senders_crud_is_fail_open_when_admin_token_unset() {
        let fixture = TestApp::new("").await;
        let sender = sender(7);

        let created = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/senders")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&sender).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        assert_eq!(json::<SenderConfig>(created).await.address, sender.address);

        let listed = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/senders")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let senders = json::<Vec<SenderConfig>>(listed).await;
        assert_eq!(senders.len(), 1);
        assert_eq!(senders[0].address, sender.address);
        assert!(fixture.runtime.watched_enabled().contains(&sender.address));

        let deleted = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/senders/{}", sender.address))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        assert!(!fixture.runtime.watched_enabled().contains(&sender.address));
    }

    #[tokio::test]
    async fn upsert_scalp_overwrites_client_exit_with_preset() {
        let fixture = TestApp::new("").await;
        let mut sender = sender(9);
        sender.mode = ExitMode::Scalp;
        sender.exit = default_exit_profile();

        let created = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/senders")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&sender).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        let saved = json::<SenderConfig>(created).await;
        assert_eq!(saved.mode, ExitMode::Scalp);
        assert_eq!(saved.exit, exit_profile_for_mode(ExitMode::Scalp).unwrap());

        let listed = json::<Vec<SenderConfig>>(
            fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/senders")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(listed[0].exit, saved.exit);
    }

    #[tokio::test]
    async fn upsert_custom_keeps_client_exit() {
        let fixture = TestApp::new("").await;
        let mut sender = sender(8);
        sender.mode = ExitMode::Custom;
        sender.exit = default_exit_profile();

        let created = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/senders")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&sender).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        let saved = json::<SenderConfig>(created).await;
        assert_eq!(saved.mode, ExitMode::Custom);
        assert_eq!(saved.exit, default_exit_profile());
    }

    #[tokio::test]
    async fn upsert_sender_without_mode_defaults_new_sender_to_hybrid() {
        let fixture = TestApp::new("").await;
        let response = post_sender_json(
            fixture.app.clone(),
            serde_json::json!({
                "address": addr(10),
                "enabled": true,
                "buy_weth": 0.25,
                "gas_gwei": 0.5,
                "exit": default_exit_profile(),
            }),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let saved = json::<SenderConfig>(response).await;
        assert_eq!(saved.mode, ExitMode::Hybrid);
        assert_eq!(saved.exit, exit_profile_for_mode(ExitMode::Hybrid).unwrap());
        assert_eq!(saved.source, SenderSource::Manual);

        let listed = fixture.store.list_senders().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].mode, ExitMode::Hybrid);
        assert_eq!(
            listed[0].exit,
            exit_profile_for_mode(ExitMode::Hybrid).unwrap()
        );
        assert_eq!(listed[0].source, SenderSource::Manual);
    }

    #[tokio::test]
    async fn upsert_sender_without_mode_preserves_existing_custom_mode_and_exit() {
        let fixture = TestApp::new("").await;
        let mut existing = sender(11);
        existing.mode = ExitMode::Custom;
        existing.exit = default_exit_profile();
        fixture.store.upsert_sender(&existing).await.unwrap();

        let mut updated_exit = default_exit_profile();
        updated_exit.max_hold_secs = Some(321);
        let response = post_sender_json(
            fixture.app.clone(),
            serde_json::json!({
                "address": existing.address,
                "enabled": false,
                "buy_weth": 0.4,
                "gas_gwei": 1.25,
                "exit": updated_exit,
            }),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let saved = json::<SenderConfig>(response).await;
        assert_eq!(saved.mode, ExitMode::Custom);
        assert_eq!(saved.exit, updated_exit);

        let stored = fixture.store.list_senders().await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].mode, ExitMode::Custom);
        assert_eq!(stored[0].exit, updated_exit);
        assert!(!stored[0].enabled);
        assert_eq!(stored[0].buy_weth, 0.4);
        assert_eq!(stored[0].gas_gwei, Some(1.25));
    }

    #[tokio::test]
    async fn upsert_sender_without_source_preserves_existing_drip_source() {
        let fixture = TestApp::new("").await;
        let mut existing = sender(12);
        existing.source = SenderSource::Drip;
        existing.drip_from = Some(addr(1));
        existing.drip_eth = Some(0.33);
        existing.last_event = Some("armed from hopper".to_owned());
        existing.armed_at = Some(Utc::now());
        fixture.store.upsert_sender(&existing).await.unwrap();

        let response = post_sender_json(
            fixture.app.clone(),
            serde_json::json!({
                "address": existing.address,
                "enabled": false,
                "buy_weth": 0.4,
                "gas_gwei": 1.25,
                "exit": default_exit_profile(),
            }),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let saved = json::<SenderConfig>(response).await;
        assert_eq!(saved.source, SenderSource::Drip);
        assert_eq!(saved.drip_from, Some(addr(1)));
        assert_eq!(saved.drip_eth, Some(0.33));
        assert_eq!(saved.last_event, Some("armed from hopper".to_owned()));
        assert_eq!(saved.armed_at, existing.armed_at);

        let stored = fixture.store.list_senders().await.unwrap();
        assert_eq!(stored[0].source, SenderSource::Drip);
        assert_eq!(stored[0].drip_from, Some(addr(1)));
        assert_eq!(stored[0].drip_eth, Some(0.33));
        assert_eq!(stored[0].last_event, Some("armed from hopper".to_owned()));
        assert_eq!(stored[0].armed_at, existing.armed_at);
    }

    #[tokio::test]
    async fn wallets_endpoint_exposes_hot_role_and_swapper_fields() {
        let fixture = TestApp::new("").await;
        fixture
            .store
            .sync_wallets(&[(addr(1), "Hot wallet".to_owned())])
            .await
            .unwrap();

        let listed = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/wallets")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);
        let wallets = json::<Vec<WalletView>>(listed).await;
        assert_eq!(wallets.len(), 1);
        assert_eq!(wallets[0].label, "Hot wallet");
        assert_eq!(wallets[0].role, "hot");
        assert_eq!(wallets[0].swapper, None);
        assert_eq!(wallets[0].swapper_eth, None);
    }

    #[tokio::test]
    async fn events_can_filter_buy_fail_kind() {
        let fixture = TestApp::new("").await;
        fixture
            .store
            .append_event("drip", "drip armed 0xabc")
            .await
            .unwrap();
        fixture
            .store
            .append_event("buy_fail", "buy fail 0xdef pre-broadcast: slippage")
            .await
            .unwrap();

        let listed = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/events?kind=buy_fail")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let events = json::<Vec<EventView>>(listed).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "buy_fail");
        assert!(events[0].message.contains("slippage"));
    }

    #[tokio::test]
    async fn positions_endpoint_lists_open_and_recent_and_flat_marks_open_position() {
        let fixture = TestApp::new("").await;
        let open_id = fixture
            .store
            .insert_position(&position(3, PositionStatus::Open))
            .await
            .unwrap();
        let closed_id = fixture
            .store
            .insert_position(&position(4, PositionStatus::Closed))
            .await
            .unwrap();
        fixture
            .store
            .record_fill(&NewFill {
                position_id: closed_id,
                side: FillSide::Sell,
                tokens: 10.0,
                eth: 0.6,
                reason: Some("tp1".to_owned()),
                tx_hash: Some(format!("0x{:064x}", 44u64)),
                at: Utc.with_ymd_and_hms(2026, 8, 14, 15, 0, 0).unwrap(),
                day_utc: "2026-08-14".to_owned(),
                realized_pnl_eth_delta: 0.5,
            })
            .await
            .unwrap();

        let positions = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/positions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(positions.status(), StatusCode::OK);
        let body = json::<PositionsResponse>(positions).await;
        assert_eq!(body.open.len(), 1);
        assert_eq!(body.open[0].id, open_id);
        assert_eq!(body.recent.len(), 1);
        assert_eq!(body.recent[0].id, closed_id);
        assert_eq!(body.recent[0].status, "closed");
        assert_eq!(body.recent[0].exit_reason.as_deref(), Some("tp1"));
        assert!(body.recent[0].exit_tx.is_some());

        let flat = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/positions/{open_id}/flat"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(flat.status(), StatusCode::NO_CONTENT);
        assert!(
            fixture
                .store
                .get_position(open_id)
                .await
                .unwrap()
                .unwrap()
                .manual_flat_requested
        );
    }

    #[tokio::test]
    async fn manual_flat_request_survives_killed_and_peak_update_race() {
        let fixture = TestApp::new("").await;
        fixture.runtime.set_killed(true);
        let open_id = fixture
            .store
            .insert_position(&position(5, PositionStatus::Open))
            .await
            .unwrap();

        let flat = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/positions/{open_id}/flat"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(flat.status(), StatusCode::NO_CONTENT);

        fixture
            .store
            .update_position(&crate::store::PositionUpdate {
                id: open_id,
                remaining_tokens: 10.0,
                peak_price: 1.5,
                last_mark_price: 1.1,
                exit: default_exit_profile(),
                legs_fired: vec![false, false],
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: None,
            })
            .await
            .unwrap();

        assert!(
            fixture
                .store
                .get_position(open_id)
                .await
                .unwrap()
                .unwrap()
                .manual_flat_requested
        );
    }

    #[tokio::test]
    async fn analytics_routes_return_today_and_requested_window() {
        let fixture = TestApp::new("").await;
        let today = utc_day(Utc::now());
        let yesterday = utc_day(Utc::now() - Duration::days(1));

        fixture
            .store
            .record_fill(&NewFill {
                position_id: 1,
                side: FillSide::Buy,
                tokens: 10.0,
                eth: 0.5,
                reason: None,
                tx_hash: None,
                at: Utc::now(),
                day_utc: today.clone(),
                realized_pnl_eth_delta: 0.0,
            })
            .await
            .unwrap();
        fixture.store.increment_buy_fails(&today).await.unwrap();
        fixture
            .store
            .record_fill(&NewFill {
                position_id: 2,
                side: FillSide::Buy,
                tokens: 5.0,
                eth: 0.25,
                reason: None,
                tx_hash: None,
                at: Utc::now() - Duration::days(1),
                day_utc: yesterday.clone(),
                realized_pnl_eth_delta: 0.0,
            })
            .await
            .unwrap();

        let today_response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/analytics/today")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let summary = json::<DaySummary>(today_response).await;
        assert_eq!(summary.day_utc, today);
        assert_eq!(summary.buys, 1);
        assert_eq!(summary.buy_fails, 1);

        let days_response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/analytics/days?n=2")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let days = json::<Vec<DaySummary>>(days_response).await;
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].day_utc, today);
        assert_eq!(days[1].day_utc, yesterday);
        assert_eq!(days[1].buys, 1);
    }

    #[tokio::test]
    async fn analytics_today_derives_unrealized_from_position_last_mark() {
        let fixture = TestApp::new("").await;
        let mut open = position(5, PositionStatus::Open);
        open.last_mark_price = 2.0;
        fixture.store.insert_position(&open).await.unwrap();

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/analytics/today")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let summary = json::<DaySummary>(response).await;
        assert!((summary.unrealized_pnl_eth - 10.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn closed_positions_cannot_be_flattened() {
        let fixture = TestApp::new("").await;
        let id = fixture
            .store
            .insert_position(&position(5, PositionStatus::Closed))
            .await
            .unwrap();

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/positions/{id}/flat"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn control_rejects_non_positive_live_numeric_defaults() {
        let fixture = TestApp::new("").await;
        let payload = ControlResponse {
            armed: true,
            killed: false,
            defaults: GlobalDefaults {
                buy_weth: 0.0,
                gas_gwei: -1.0,
                exit: default_exit_profile(),
            },
            auto_arm_from_drips: true,
        };
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn put_control_auto_arm_from_drips_false_round_trips() {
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
                            "armed": false,
                            "killed": false,
                            "defaults": GlobalDefaults::default(),
                            "auto_arm_from_drips": false,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = json::<serde_json::Value>(response).await;
        assert_eq!(body["auto_arm_from_drips"], false);

        let control = fixture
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
        assert_eq!(control.status(), StatusCode::OK);
        let get_body = json::<serde_json::Value>(control).await;
        assert_eq!(get_body["auto_arm_from_drips"], false);
    }

    #[tokio::test]
    async fn get_hubs_returns_three_after_sync() {
        let fixture = TestApp::new("").await;
        let response = fixture
            .app
            .clone()
            .oneshot(Request::builder().uri("/hubs").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let hubs = json::<Vec<crate::types::HubConfig>>(response).await;
        assert_eq!(hubs.len(), 3);
    }

    #[tokio::test]
    async fn get_events_returns_empty_list() {
        let fixture = TestApp::new("").await;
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
        let events = json::<Vec<serde_json::Value>>(response).await;
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn sender_rejects_non_positive_buy_and_gas() {
        let fixture = TestApp::new("").await;
        let mut invalid = sender(7);
        invalid.buy_weth = 0.0;
        invalid.gas_gwei = Some(0.0);
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/senders")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&invalid).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
