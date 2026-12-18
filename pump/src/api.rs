use crate::analytics::{self, DaySummary};
use crate::config::Config;
use crate::exec::{transfer_native_eth, ExecError};
use crate::portfolio::EthUsdCache;
use crate::rebalance::RebalanceGate;
use crate::runtime::RuntimeState;
use crate::store::{PositionRecord, PositionStatus, Store, StoredGlobals, WalletRecord};
use crate::types::{GlobalDefaults, SenderConfig};
use crate::wallet::{WalletPool, GAS_FLOOR_WEI};
use alloy::primitives::{Address, B256, U256};
use axum::{
    extract::{Path, Query, State},
    http::{header, header::AUTHORIZATION, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{atomic::Ordering, Arc, RwLock},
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
    cfg: Option<Arc<Config>>,
    rebalance_gate: Option<RebalanceGate>,
    eth_usd: Arc<EthUsdCache>,
}

impl ApiState {
    pub fn new(store: Store, runtime: RuntimeState, admin_token: String) -> Self {
        Self {
            store,
            runtime,
            admin_token,
            marks: Arc::new(RwLock::new(HashMap::new())),
            pool: None,
            cfg: None,
            rebalance_gate: None,
            eth_usd: Arc::new(EthUsdCache::new()),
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

    pub fn with_config(self, cfg: Arc<Config>) -> Self {
        Self {
            cfg: Some(cfg),
            ..self
        }
    }

    pub fn with_rebalance_gate(self, gate: RebalanceGate) -> Self {
        Self {
            rebalance_gate: Some(gate),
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
        .route("/senders", get(list_senders).post(upsert_sender))
        .route("/leaders", get(list_senders).post(upsert_sender))
        .route("/senders/:addr", delete(delete_sender))
        .route("/leaders/:addr", delete(delete_sender))
        .route("/treasuries", get(list_treasuries))
        .route("/treasuries/:addr", put(put_treasury))
        .route("/callback-sinks", get(list_callback_sinks))
        .route("/callback-sinks/:addr", put(put_callback_sink))
        .route("/wallets", get(list_wallets))
        .route("/portfolio", get(get_portfolio))
        .route("/wallets/:addr", put(put_wallet))
        .route("/wallet/sweep", post(sweep_wallet))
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

fn default_on() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct ControlResponse {
    armed: bool,
    killed: bool,
    auto_arm: bool,
    #[serde(default = "default_on")]
    copy_leftover: bool,
    #[serde(default = "default_on")]
    copy_callback: bool,
    defaults: GlobalDefaults,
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
    #[serde(default)]
    arm_bot: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct PositionView {
    id: i64,
    token: Address,
    sender: Address,
    wallet_address: Option<Address>,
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
    realized_pnl_eth: f64,
    unrealized_pnl_eth: f64,
    nonce: Option<u64>,
    #[serde(default)]
    seeded: bool,
}

#[derive(Debug, Serialize)]
struct PortfolioView {
    cash_eth: f64,
    bags_eth: f64,
    port_eth: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    eth_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port_usd: Option<f64>,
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
    let day = utc_day(Utc::now());
    let marks = analytics_marks(&state).await?;
    let sqlite_wallets = state
        .store
        .list_wallets()
        .await
        .map_err(ApiError::internal)?;
    let sqlite_by_addr: HashMap<Address, WalletRecord> = sqlite_wallets
        .iter()
        .map(|wallet| (wallet.address, wallet.clone()))
        .collect();
    let wallets: Vec<WalletRecord> = if let Some(pool) = &state.pool {
        pool.slots
            .iter()
            .map(|slot| {
                let address = slot.wallet.address;
                sqlite_by_addr
                    .get(&address)
                    .cloned()
                    .unwrap_or(WalletRecord {
                        address,
                        enabled: slot.enabled.load(Ordering::Relaxed),
                        label: slot.label.clone(),
                        seeded: false,
                    })
            })
            .collect()
    } else {
        sqlite_wallets
    };
    let mut views = Vec::with_capacity(wallets.len());
    for wallet in wallets {
        let (realized_pnl_eth, unrealized_pnl_eth) = state
            .store
            .wallet_day_pnl(&day, wallet.address, &marks)
            .await
            .map_err(ApiError::internal)?;
        views.push(wallet_view(
            &wallet,
            state.pool.as_ref(),
            realized_pnl_eth,
            unrealized_pnl_eth,
        ));
    }
    Ok(Json(views))
}

async fn get_portfolio(State(state): State<ApiState>) -> Result<Json<PortfolioView>, ApiError> {
    if let Some(pool) = &state.pool {
        pool.refresh_balances().await;
    }
    let cash_eth = match &state.pool {
        Some(pool) => crate::portfolio::cash_eth(
            pool.slots
                .iter()
                .map(|slot| pool.balance_wei(slot.wallet.address)),
        ),
        None => 0.0,
    };
    let opens = state
        .store
        .list_open_positions()
        .await
        .map_err(ApiError::internal)?;
    let bags_eth = crate::portfolio::bags_eth(&opens);
    let port_eth = cash_eth + bags_eth;
    let fetched = if cfg!(test) {
        None
    } else {
        crate::portfolio::fetch_eth_usd().await
    };
    let eth_usd = state.eth_usd.resolve(std::time::Instant::now(), fetched);
    Ok(Json(PortfolioView {
        cash_eth,
        bags_eth,
        port_eth,
        eth_usd,
        port_usd: eth_usd.map(|spot| spot * port_eth),
    }))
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
    let day = utc_day(Utc::now());
    let marks = analytics_marks(&state).await?;
    let (realized_pnl_eth, unrealized_pnl_eth) = state
        .store
        .wallet_day_pnl(&day, wallet.address, &marks)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(wallet_view(
        &wallet,
        state.pool.as_ref(),
        realized_pnl_eth,
        unrealized_pnl_eth,
    )))
}

#[derive(Debug, Deserialize)]
struct SweepRequest {
    from: Address,
    to: Address,
    amount_eth: f64,
}

#[derive(Debug, Serialize)]
struct SweepResponse {
    tx_hash: B256,
}

fn pool_slot<'a>(pool: &'a WalletPool, address: Address) -> Option<&'a crate::wallet::WalletGuard> {
    pool.slots
        .iter()
        .find(|slot| slot.wallet.address == address)
}

fn sweep_amount_wei(amount_eth: f64) -> Result<U256, ApiError> {
    if !amount_eth.is_finite() || amount_eth <= 0.0 {
        return Err(ApiError::bad_request("amount-invalid"));
    }
    let wei = amount_eth * 1e18;
    if !wei.is_finite() || wei <= 0.0 || wei > u128::MAX as f64 {
        return Err(ApiError::bad_request("amount-invalid"));
    }
    let amount_wei = U256::from(wei as u128);
    if amount_wei.is_zero() {
        return Err(ApiError::bad_request("amount-invalid"));
    }
    Ok(amount_wei)
}

async fn sweep_wallet(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<SweepRequest>,
) -> Result<Json<SweepResponse>, ApiError> {
    ensure_admin(&state, &headers)?;
    if state.runtime.snapshot().killed {
        return Err(ApiError::conflict("killed"));
    }
    let Some(pool) = state.pool.as_ref() else {
        return Err(ApiError::internal("wallet pool not configured"));
    };
    if req.from == req.to
        || pool_slot(pool, req.from).is_none()
        || pool_slot(pool, req.to).is_none()
    {
        return Err(ApiError::bad_request("not-pool-pair"));
    }
    let amount_wei = sweep_amount_wei(req.amount_eth)?;
    let balance = pool.balance_wei(req.from).unwrap_or(U256::ZERO);
    if balance < amount_wei + U256::from(GAS_FLOOR_WEI) {
        return Err(ApiError::bad_request("gas-floor"));
    }
    let slot = pool_slot(pool, req.from).expect("from validated against pool slots");
    if slot.nonce.stuck().is_some() {
        return Err(ApiError::conflict("nonce-stuck"));
    }
    let Some(held) = slot.send_lock.try_lock_owned() else {
        return Err(ApiError::conflict("wallet-busy"));
    };
    let cfg = state
        .cfg
        .as_ref()
        .ok_or_else(|| ApiError::internal("config not configured"))?;
    let gas_gwei = state.runtime.snapshot().defaults.gas_gwei;
    let tx_hash = transfer_native_eth(
        cfg,
        &slot.wallet,
        slot.nonce.as_ref(),
        &slot.send_lock,
        Some(held),
        &state.runtime,
        req.to,
        amount_wei,
        gas_gwei,
    )
    .await
    .map_err(exec_to_api_error)?;
    pool.refresh_slot(req.from).await;
    pool.refresh_slot(req.to).await;
    state
        .store
        .append_event(
            "sweep",
            &format!("{} -> {} {} {tx_hash}", req.from, req.to, req.amount_eth),
        )
        .await
        .map_err(ApiError::internal)?;
    if let (Some(gate), Some(pool), Some(cfg)) = (
        state.rebalance_gate.as_ref(),
        state.pool.as_ref(),
        state.cfg.as_ref(),
    ) {
        crate::rebalance::spawn_try_rebalance_live(crate::rebalance::rebalance_ctx(
            Arc::clone(pool),
            state.store.clone(),
            state.runtime.clone(),
            Arc::clone(cfg),
            Arc::clone(gate),
        ));
    }
    Ok(Json(SweepResponse { tx_hash }))
}

fn exec_to_api_error(error: ExecError) -> ApiError {
    match error {
        ExecError::BlockedByStuckNonce { .. } => ApiError::conflict("nonce-stuck"),
        ExecError::PreBroadcast(message) if message.contains("runtime killed") => {
            ApiError::conflict("killed")
        }
        other => ApiError::internal(other),
    }
}

async fn get_control(State(state): State<ApiState>) -> Result<Json<ControlResponse>, ApiError> {
    let globals = state
        .store
        .load_globals()
        .await
        .map_err(ApiError::internal)?;
    let auto_arm = state
        .store
        .auto_arm_from_drips()
        .await
        .map_err(ApiError::internal)?;
    let copy_leftover = state
        .store
        .copy_leftover()
        .await
        .map_err(ApiError::internal)?;
    let copy_callback = state
        .store
        .copy_callback()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(control_from_store(
        globals,
        auto_arm,
        copy_leftover,
        copy_callback,
    )))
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
    state
        .store
        .set_all_senders_buy_weth(globals.defaults.buy_weth)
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
        .set_auto_arm_from_drips(req.auto_arm)
        .await
        .map_err(ApiError::internal)?;
    state
        .store
        .set_copy_leftover(req.copy_leftover)
        .await
        .map_err(ApiError::internal)?;
    state
        .store
        .set_copy_callback(req.copy_callback)
        .await
        .map_err(ApiError::internal)?;
    state
        .runtime
        .reload_from_store(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(control_from_store(
        globals,
        req.auto_arm,
        req.copy_leftover,
        req.copy_callback,
    )))
}

async fn list_senders(State(state): State<ApiState>) -> Result<Json<Vec<SenderConfig>>, ApiError> {
    let senders = state
        .store
        .list_senders()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(senders))
}

async fn list_treasuries(
    State(state): State<ApiState>,
) -> Result<Json<Vec<crate::types::TreasuryConfig>>, ApiError> {
    let rows = state
        .store
        .list_treasuries()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(rows))
}

async fn put_treasury(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<String>,
    Json(req): Json<ToggleRequest>,
) -> Result<Json<crate::types::TreasuryConfig>, ApiError> {
    ensure_admin(&state, &headers)?;
    let address: Address = addr
        .parse()
        .map_err(|_| ApiError::bad_request("invalid treasury address"))?;
    let existing = state
        .store
        .list_treasuries()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|row| row.address == address)
        .ok_or_else(|| ApiError::not_found("treasury not found"))?;
    let updated = crate::types::TreasuryConfig {
        enabled: req.enabled,
        ..existing
    };
    state
        .store
        .upsert_treasury(&updated)
        .await
        .map_err(ApiError::internal)?;
    state
        .runtime
        .reload_from_store(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(updated))
}

async fn list_callback_sinks(
    State(state): State<ApiState>,
) -> Result<Json<Vec<crate::types::CallbackSink>>, ApiError> {
    let rows = state
        .store
        .list_callback_sinks()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(rows))
}

async fn put_callback_sink(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<String>,
    Json(req): Json<ToggleRequest>,
) -> Result<Json<crate::types::CallbackSink>, ApiError> {
    ensure_admin(&state, &headers)?;
    let address: Address = addr
        .parse()
        .map_err(|_| ApiError::bad_request("invalid callback sink address"))?;
    let existing = state
        .store
        .list_callback_sinks()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|row| row.address == address)
        .ok_or_else(|| ApiError::not_found("callback sink not found"))?;
    let updated = crate::types::CallbackSink {
        enabled: req.enabled,
        ..existing
    };
    state
        .store
        .upsert_callback_sink(&updated)
        .await
        .map_err(ApiError::internal)?;
    state
        .runtime
        .reload_from_store(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(updated))
}

async fn list_hoppers(
    State(state): State<ApiState>,
) -> Result<Json<Vec<crate::types::HopperRow>>, ApiError> {
    let rows = state
        .store
        .list_hoppers()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(rows))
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
    let sender = SenderConfig {
        address: req.address,
        enabled: req.enabled,
        buy_weth: req.buy_weth,
        gas_gwei: req.gas_gwei,
        mode,
        exit,
        source: existing
            .as_ref()
            .map(|s| s.source)
            .unwrap_or(crate::types::LeaderSource::Manual),
        drip_from: existing.as_ref().and_then(|s| s.drip_from),
        drip_eth: existing.as_ref().and_then(|s| s.drip_eth),
        last_event: existing.as_ref().and_then(|s| s.last_event.clone()),
    };
    validate_sender(&sender)?;

    if req.arm_bot {
        if state.runtime.snapshot().killed {
            return Err(ApiError {
                status: StatusCode::CONFLICT,
                message: "clear kill first".to_owned(),
            });
        }
        state
            .store
            .set_armed(true)
            .await
            .map_err(ApiError::internal)?;
        state.runtime.set_armed(true);
    }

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

fn control_from_store(
    globals: StoredGlobals,
    auto_arm: bool,
    copy_leftover: bool,
    copy_callback: bool,
) -> ControlResponse {
    ControlResponse {
        armed: globals.armed,
        killed: globals.killed,
        auto_arm,
        copy_leftover,
        copy_callback,
        defaults: globals.defaults,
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
            wallet_address: position.wallet_address,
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

fn wallet_view(
    wallet: &WalletRecord,
    pool: Option<&Arc<WalletPool>>,
    realized_pnl_eth: f64,
    unrealized_pnl_eth: f64,
) -> WalletView {
    let slot = pool.and_then(|pool| {
        pool.slots
            .iter()
            .find(|slot| slot.wallet.address == wallet.address)
    });
    let status = if !wallet.enabled {
        "off"
    } else if slot.is_some_and(|slot| slot.nonce.stuck().is_some()) {
        "stuck"
    } else {
        "ready"
    };
    WalletView {
        address: wallet.address,
        enabled: wallet.enabled,
        label: wallet.label.clone(),
        eth: wei_to_eth(pool.and_then(|pool| pool.balance_wei(wallet.address))),
        status: status.to_owned(),
        role: "hot".to_owned(),
        swapper: None,
        swapper_eth: None,
        swapper_label: None,
        realized_pnl_eth,
        unrealized_pnl_eth,
        nonce: slot.map(|slot| slot.nonce.peek_next()),
        seeded: wallet.seeded,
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
    use crate::types::{default_exit_profile, exit_profile_for_mode, DetectSource, ExitMode};
    use alloy::primitives::U256;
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
            Self::build(admin_token, None).await
        }

        async fn with_pool(admin_token: &str, pool: Arc<WalletPool>) -> Self {
            Self::build(admin_token, Some(pool)).await
        }

        async fn build(admin_token: &str, pool: Option<Arc<WalletPool>>) -> Self {
            let db = NamedTempFile::new().unwrap();
            let url = format!("sqlite://{}", db.path().display());
            let store = Store::connect(&url).await.unwrap();
            store
                .save_globals(&StoredGlobals {
                    armed: true,
                    killed: false,
                    defaults: GlobalDefaults::default(),
                })
                .await
                .unwrap();
            let runtime = RuntimeState::load_from_store(&store).await.unwrap();
            let mut state = ApiState::new(store.clone(), runtime.clone(), admin_token.to_owned());
            if let Some(pool) = pool {
                state = state.with_pool(pool);
            }
            let app = router(state);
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
            source: crate::types::LeaderSource::Manual,
            drip_from: None,
            drip_eth: None,
            last_event: None,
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
        assert!(html.contains("dormant-pump"));
        assert!(html.contains("Watch &amp; arm"));
        assert!(html.contains("/app.js"));
        assert!(html.contains("id=\"unkill\""));
        assert!(html.contains("id=\"watch-arm\""));
        assert!(html.contains("id=\"watch-only\""));
        assert!(html.contains("<th>Mode</th>"));
        assert!(html.contains("id=\"portfolio-nav\""));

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
        assert!(javascript.contains("patchControl({ killed: false })"));
        assert!(javascript.contains("flatten every open"));
        assert!(javascript.contains("arm_bot: armBot"));
        assert!(javascript.contains("setLeaderMode"));
        assert!(javascript.contains("pulse — hybrid + 12s dead-open + 8m"));
        assert!(javascript.contains(
            "[\"scalp\", \"hybrid\", \"trim\", \"runner\", \"bank\", \"ride\", \"pulse\"]"
        ));
        assert!(javascript.contains("bank — quiet 26s, 70% @ +18%, 8m"));
        assert!(javascript.contains("ride — quiet 26s, 25/25/25 @ +18/+40/+80, 8m"));
        assert!(javascript
            .contains("[\"scalp\", \"hybrid\", \"trim\", \"runner\", \"bank\", \"ride\"]"));
        assert!(javascript.contains("mode: \"hybrid\""));
        assert!(javascript.contains("leader.source === \"callback\" ? \"cb\""));
        assert!(javascript.contains("leader.last_event"));
        assert!(javascript.contains("function groupCallbackPrinters"));
        assert!(javascript.contains("row.drip_from"));
        assert!(javascript.contains("function groupHoppersByVia"));
        assert!(javascript.contains("function hopperIsStale"));
        assert!(javascript.contains("hopper.via"));
        assert!(javascript.contains("paintCallbackDesk"));
        assert!(javascript.contains("paintHopperGroups"));
        assert!(javascript.contains("showDeskTab"));
        assert!(html.contains("id=\"tab-btn-callback\""));
        assert!(html.contains("id=\"callback-groups\""));
        assert!(html.contains("id=\"hopper-groups\""));
        assert!(html.contains("0.0054 scalp"));
        assert!(!html.contains("id=\"callback-leaders-table\""));
        assert!(!html.contains("id=\"hoppers-table\""));
        assert!(html.contains("id=\"sink-row\""));
        assert!(html.contains("id=\"copy-leftover\""));
        assert!(html.contains("id=\"copy-callback\""));
        assert!(html.contains("Instant callback"));
        assert!(html.contains("Leftover-follow"));
        assert!(javascript.contains("copy_leftover: patch.copy_leftover"));
        assert!(javascript.contains("copy_callback: patch.copy_callback"));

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
        let css_bytes = to_bytes(css.into_body(), usize::MAX).await.unwrap();
        let stylesheet = String::from_utf8(css_bytes.to_vec()).unwrap();
        assert!(stylesheet.contains(".badge.cb"));
        assert!(stylesheet.contains(".desk-group"));
    }

    #[tokio::test]
    async fn watch_and_arm_enables_leader_and_arms_bot() {
        let fixture = TestApp::new("").await;
        fixture.store.set_armed(false).await.unwrap();
        fixture.runtime.set_armed(false);

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/leaders")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "address": addr(12),
                            "enabled": true,
                            "buy_weth": 0.005,
                            "gas_gwei": null,
                            "mode": "hybrid",
                            "exit": default_exit_profile(),
                            "arm_bot": true,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved = json::<SenderConfig>(response).await;
        assert!(saved.enabled);
        assert_eq!(saved.mode, ExitMode::Hybrid);
        assert!(fixture.runtime.snapshot().armed);
        assert!(fixture.runtime.watched_enabled().contains(&addr(12)));
        assert!(fixture.store.load_globals().await.unwrap().armed);
    }

    #[tokio::test]
    async fn watch_and_arm_returns_409_when_killed() {
        let fixture = TestApp::new("").await;
        fixture.runtime.set_killed(true);

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/leaders")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "address": addr(13),
                            "enabled": true,
                            "buy_weth": 0.005,
                            "gas_gwei": null,
                            "mode": "hybrid",
                            "exit": default_exit_profile(),
                            "arm_bot": true,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let err: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(err["error"], "clear kill first");
        assert!(fixture.runtime.snapshot().killed);
        assert!(fixture.store.list_senders().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn watch_only_enables_leader_without_arming() {
        let fixture = TestApp::new("").await;
        fixture.store.set_armed(false).await.unwrap();
        fixture.runtime.set_armed(false);

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/leaders")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "address": addr(14),
                            "enabled": true,
                            "buy_weth": 0.005,
                            "gas_gwei": null,
                            "mode": "hybrid",
                            "exit": default_exit_profile(),
                            "arm_bot": false,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!fixture.runtime.snapshot().armed);
        assert!(fixture.runtime.watched_enabled().contains(&addr(14)));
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
        assert!(body.auto_arm);
        assert!(body.copy_leftover);
        assert!(body.copy_callback);
        assert_eq!(body.defaults, GlobalDefaults::default());
    }

    #[tokio::test]
    async fn put_control_requires_bearer_when_configured() {
        let fixture = TestApp::new("secret").await;
        let payload = ControlResponse {
            armed: false,
            killed: true,
            auto_arm: false,
            copy_leftover: true,
            copy_callback: true,
            defaults: GlobalDefaults {
                buy_weth: 0.4,
                gas_gwei: 0.8,
                exit: default_exit_profile(),
            },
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
        assert!(!fixture.store.auto_arm_from_drips().await.unwrap());
        assert!(fixture.store.copy_leftover().await.unwrap());
        assert!(fixture.store.copy_callback().await.unwrap());

        let snapshot = fixture.runtime.snapshot();
        assert!(!snapshot.armed);
        assert!(snapshot.killed);
        assert_eq!(snapshot.defaults.gas_gwei, 0.8);
        assert!(!snapshot.auto_arm_from_drips);
        assert!(snapshot.copy_leftover);
        assert!(snapshot.copy_callback);
    }

    #[tokio::test]
    async fn put_control_persists_copy_rails() {
        let fixture = TestApp::new("").await;
        let payload = ControlResponse {
            armed: true,
            killed: false,
            auto_arm: true,
            copy_leftover: false,
            copy_callback: false,
            defaults: GlobalDefaults::default(),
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
        assert_eq!(json::<ControlResponse>(response).await, payload);
        assert!(!fixture.store.copy_leftover().await.unwrap());
        assert!(!fixture.store.copy_callback().await.unwrap());
        let snapshot = fixture.runtime.snapshot();
        assert!(!snapshot.copy_leftover);
        assert!(!snapshot.copy_callback);
        assert!(snapshot.auto_arm_from_drips);
    }

    #[tokio::test]
    async fn put_control_omitted_copy_rails_stay_on() {
        let fixture = TestApp::new("").await;
        fixture.store.set_copy_leftover(false).await.unwrap();
        fixture.store.set_copy_callback(false).await.unwrap();
        let body = serde_json::json!({
            "armed": true,
            "killed": false,
            "auto_arm": true,
            "defaults": GlobalDefaults::default(),
        });
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let got = json::<ControlResponse>(response).await;
        assert!(got.copy_leftover);
        assert!(got.copy_callback);
        assert!(fixture.store.copy_leftover().await.unwrap());
        assert!(fixture.store.copy_callback().await.unwrap());
    }

    #[tokio::test]
    async fn put_control_stamps_global_buy_weth_on_every_leader() {
        let fixture = TestApp::new("").await;
        fixture.store.upsert_sender(&sender(1)).await.unwrap();
        let mut other = sender(2);
        other.buy_weth = 0.01;
        fixture.store.upsert_sender(&other).await.unwrap();

        let payload = ControlResponse {
            armed: true,
            killed: false,
            auto_arm: true,
            copy_leftover: true,
            copy_callback: true,
            defaults: GlobalDefaults {
                buy_weth: 0.4,
                gas_gwei: 1.0,
                exit: default_exit_profile(),
            },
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

        let senders = fixture.store.list_senders().await.unwrap();
        assert_eq!(senders.len(), 2);
        assert!(senders.iter().all(|row| row.buy_weth == 0.4));
        let snapshot = fixture.runtime.snapshot();
        assert!(snapshot.senders.values().all(|row| row.buy_weth == 0.4));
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
            auto_arm: true,
            copy_leftover: true,
            copy_callback: true,
            defaults: GlobalDefaults::default(),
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
    async fn upsert_bank_overwrites_client_exit_with_preset() {
        let fixture = TestApp::new("").await;
        let mut sender = sender(13);
        sender.mode = ExitMode::Bank;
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
        assert_eq!(saved.mode, ExitMode::Bank);
        assert_eq!(saved.exit, exit_profile_for_mode(ExitMode::Bank).unwrap());
        assert_eq!(saved.exit.tp_quiet_secs, Some(26));
        assert_eq!(saved.exit.tp_legs[0].sell_pct, 70.0);
    }

    #[tokio::test]
    async fn upsert_ride_overwrites_client_exit_with_preset() {
        let fixture = TestApp::new("").await;
        let mut sender = sender(14);
        sender.mode = ExitMode::Ride;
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
        assert_eq!(saved.mode, ExitMode::Ride);
        assert_eq!(saved.exit, exit_profile_for_mode(ExitMode::Ride).unwrap());
        assert_eq!(saved.exit.tp_legs.len(), 3);
        assert_eq!(saved.exit.tp_quiet_secs, Some(26));
    }

    #[tokio::test]
    async fn upsert_pulse_overwrites_client_exit_with_preset() {
        let fixture = TestApp::new("").await;
        let mut sender = sender(12);
        sender.mode = ExitMode::Pulse;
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
        assert_eq!(saved.mode, ExitMode::Pulse);
        assert_eq!(saved.exit, exit_profile_for_mode(ExitMode::Pulse).unwrap());
        assert_eq!(saved.exit.dead_open_secs, Some(12));
        assert_eq!(saved.exit.max_hold_secs, Some(480));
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

        let listed = fixture.store.list_senders().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].mode, ExitMode::Hybrid);
        assert_eq!(
            listed[0].exit,
            exit_profile_for_mode(ExitMode::Hybrid).unwrap()
        );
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
            auto_arm: true,
            copy_leftover: true,
            copy_callback: true,
            defaults: GlobalDefaults {
                buy_weth: 0.0,
                gas_gwei: -1.0,
                exit: default_exit_profile(),
            },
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

    #[tokio::test]
    async fn put_treasury_updates_enabled_flag_and_persists() {
        let fixture = TestApp::new("").await;
        let treasury = crate::types::TreasuryConfig {
            address: addr(21),
            enabled: true,
            label: "spinner".to_owned(),
            last_out_at: None,
            last_out_eth: None,
            last_out_to: None,
        };
        fixture.store.upsert_treasury(&treasury).await.unwrap();

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/treasuries/{}", treasury.address))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({ "enabled": false })).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let rows = fixture.store.list_treasuries().await.unwrap();
        let saved = rows
            .into_iter()
            .find(|row| row.address == treasury.address)
            .unwrap();
        assert!(!saved.enabled);
        assert_eq!(saved.label, "spinner");
    }

    #[tokio::test]
    async fn callback_sinks_list_and_toggle() {
        let fixture = TestApp::new("").await;
        fixture.store.sync_desk_treasuries().await.unwrap();
        let listed = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/callback-sinks")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);
        let sinks = json::<Vec<crate::types::CallbackSink>>(listed).await;
        assert_eq!(sinks.len(), 4);
        let sink = sinks[0].address;
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/callback-sinks/{sink}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({ "enabled": false })).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved = fixture
            .store
            .list_callback_sinks()
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.address == sink)
            .unwrap();
        assert!(!saved.enabled);
    }

    #[tokio::test]
    async fn hoppers_endpoint_lists_inserted_rows() {
        let fixture = TestApp::new("").await;
        let hopper = addr(22);
        fixture
            .store
            .upsert_hopper(hopper, "drip", 8.4, None)
            .await
            .unwrap();

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/hoppers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let rows: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        let first = &rows.as_array().unwrap()[0];
        assert_eq!(first["address"], hopper.to_string());
        assert_eq!(first["via"], "drip");
        assert_eq!(first["drip_eth"], 8.4);
        assert!(first["created_at"].as_str().is_some());
    }

    #[tokio::test]
    async fn wallets_endpoint_includes_pnl_fields() {
        let fixture = TestApp::new("").await;
        let wallet = addr(99);
        fixture
            .store
            .sync_wallets(&[(wallet, "w99".to_owned())])
            .await
            .unwrap();

        let response = fixture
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
        assert_eq!(response.status(), StatusCode::OK);

        let body = json::<Vec<serde_json::Value>>(response).await;
        assert_eq!(body.len(), 1);
        assert!(body[0].get("realized_pnl_eth").is_some());
        assert!(body[0].get("unrealized_pnl_eth").is_some());
        assert_eq!(body[0]["realized_pnl_eth"].as_f64(), Some(0.0));
        assert_eq!(body[0]["unrealized_pnl_eth"].as_f64(), Some(0.0));
        assert_eq!(body[0]["seeded"], false);
        assert!(body[0].get("nonce").is_some());
        assert!(body[0]["nonce"].is_null());
    }

    #[tokio::test]
    async fn wallets_endpoint_reports_seeded() {
        let fixture = TestApp::new("").await;
        let wallet = addr(99);
        fixture
            .store
            .sync_wallets(&[(wallet, "w99".to_owned())])
            .await
            .unwrap();
        fixture.store.mark_wallet_seeded(wallet).await.unwrap();
        let response = fixture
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
        let body = json::<Vec<serde_json::Value>>(response).await;
        assert_eq!(body[0]["seeded"], true);
    }

    #[tokio::test]
    async fn wallets_endpoint_lists_only_pool_slots() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let fixture = TestApp::with_pool("", Arc::clone(&pool)).await;
        let pool_wallets: Vec<_> = pool
            .slots
            .iter()
            .map(|slot| (slot.wallet.address, slot.label.clone()))
            .collect();
        fixture.store.sync_wallets(&pool_wallets).await.unwrap();
        let stale = addr(0xee);
        fixture
            .store
            .sync_wallets(&[(stale, "stale".to_owned())])
            .await
            .unwrap();

        let response = fixture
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
        assert_eq!(response.status(), StatusCode::OK);

        let body = json::<Vec<serde_json::Value>>(response).await;
        assert_eq!(body.len(), 2);
        let returned: std::collections::HashSet<_> = body
            .iter()
            .map(|row| row["address"].as_str().unwrap().to_ascii_lowercase())
            .collect();
        for slot in &pool.slots {
            assert!(returned.contains(&slot.wallet.address.to_string().to_ascii_lowercase()));
        }
        assert!(!returned.contains(&stale.to_string().to_ascii_lowercase()));
    }

    #[tokio::test]
    async fn positions_endpoint_includes_wallet_address() {
        let fixture = TestApp::new("").await;
        let wallet: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let day = utc_day(Utc::now());
        let buy = NewFill {
            position_id: 0,
            side: FillSide::Buy,
            tokens: 10.0,
            eth: 1.0,
            reason: None,
            tx_hash: Some(
                "0x00000000000000000000000000000000000000000000000000000000000000ab".to_owned(),
            ),
            at: Utc::now(),
            day_utc: day,
            realized_pnl_eth_delta: 0.0,
        };
        fixture
            .store
            .commit_buy_entry(&position(7, PositionStatus::Open), &buy, wallet)
            .await
            .unwrap();

        let response = fixture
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
        assert_eq!(response.status(), StatusCode::OK);

        let body = json::<PositionsResponse>(response).await;
        assert_eq!(body.open.len(), 1);
        assert_eq!(body.open[0].wallet_address, Some(wallet));
    }

    async fn sweep_error(
        app: Router,
        from: Address,
        to: Address,
        amount_eth: f64,
    ) -> (StatusCode, String) {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/wallet/sweep")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({
                            "from": from,
                            "to": to,
                            "amount_eth": amount_eth,
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let error = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["error"]
            .as_str()
            .unwrap()
            .to_owned();
        (status, error)
    }

    #[tokio::test]
    async fn sweep_rejects_non_pool_dest() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = Address::from([0xde; 20]);
        let (status, error) = sweep_error(
            TestApp::with_pool("", Arc::clone(&pool)).await.app,
            from,
            to,
            0.01,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "not-pool-pair");
    }

    #[tokio::test]
    async fn sweep_rejects_same_address() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let (status, error) = sweep_error(
            TestApp::with_pool("", Arc::clone(&pool)).await.app,
            from,
            from,
            0.01,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "not-pool-pair");
    }

    #[tokio::test]
    async fn sweep_rejects_gas_floor() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        let amount_eth = 0.01;
        let amount_wei = U256::from((amount_eth * 1e18) as u128);
        pool.set_test_balance(
            0,
            amount_wei + U256::from(crate::wallet::GAS_FLOOR_WEI) - U256::from(1u64),
        );
        let (status, error) = sweep_error(
            TestApp::with_pool("", Arc::clone(&pool)).await.app,
            from,
            to,
            amount_eth,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "gas-floor");
    }

    #[tokio::test]
    async fn sweep_conflicts_when_lock_held() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let picked = pool.pick_ready(U256::ZERO, &HashMap::new()).unwrap();
        let from = picked.slot.wallet.address;
        let to = pool
            .slots
            .iter()
            .find(|slot| slot.wallet.address != from)
            .unwrap()
            .wallet
            .address;
        let (status, error) = sweep_error(
            TestApp::with_pool("", Arc::clone(&pool)).await.app,
            from,
            to,
            0.01,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error, "wallet-busy");
        drop(picked);
    }

    #[tokio::test]
    async fn sweep_rejects_sub_wei_amount() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        let (status, error) = sweep_error(
            TestApp::with_pool("", Arc::clone(&pool)).await.app,
            from,
            to,
            1e-19,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "amount-invalid");
    }

    #[tokio::test]
    async fn sweep_conflicts_when_nonce_stuck() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        pool.slots[0].nonce.mark_stuck(7, None, false);
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        pool.set_test_balance(0, U256::from(15_000_000_000_000_000u128));
        let (status, error) = sweep_error(
            TestApp::with_pool("", Arc::clone(&pool)).await.app,
            from,
            to,
            0.01,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error, "nonce-stuck");
    }

    #[tokio::test]
    async fn sweep_conflicts_when_killed() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        let fixture = TestApp::with_pool("", Arc::clone(&pool)).await;
        fixture.runtime.set_killed(true);
        let (status, error) = sweep_error(fixture.app, from, to, 0.01).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error, "killed");
    }

    fn eth_wei(eth: f64) -> U256 {
        U256::from((eth * 1e18) as u128)
    }

    #[tokio::test]
    async fn portfolio_sums_cash_and_open_bags() {
        let pool = Arc::new(WalletPool::from_test_slots(3));
        pool.set_test_balance(0, eth_wei(1.0));
        pool.set_test_balance(1, eth_wei(0.5));
        pool.set_test_balance(2, eth_wei(0.25));
        let fixture = TestApp::with_pool("", Arc::clone(&pool)).await;
        pool.slots[2].enabled.store(false, Ordering::Relaxed);
        fixture
            .store
            .set_wallet_enabled(pool.slots[2].wallet.address, false)
            .await
            .unwrap();

        let mut marked = position(3, PositionStatus::Open);
        marked.remaining_tokens = 10.0;
        marked.entry_price = 0.01;
        marked.last_mark_price = 0.02;
        fixture.store.insert_position(&marked).await.unwrap();

        let mut closed = position(4, PositionStatus::Closed);
        closed.remaining_tokens = 10.0;
        closed.last_mark_price = 0.02;
        fixture.store.insert_position(&closed).await.unwrap();

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/portfolio")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = json::<serde_json::Value>(response).await;
        assert!((body["cash_eth"].as_f64().unwrap() - 1.75).abs() < 1e-9);
        assert!((body["bags_eth"].as_f64().unwrap() - 0.2).abs() < 1e-9);
        assert!((body["port_eth"].as_f64().unwrap() - 1.95).abs() < 1e-9);
        let unrealized = 0.1;
        assert!((body["port_eth"].as_f64().unwrap() - (1.75 + unrealized)).abs() > 1e-9);
    }

    #[tokio::test]
    async fn portfolio_omits_usd_when_cache_empty_and_fetch_fails() {
        let fixture = TestApp::new("").await;
        let response = fixture
            .app
            .oneshot(
                Request::builder()
                    .uri("/portfolio")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = json::<serde_json::Value>(response).await;
        assert_eq!(body["cash_eth"].as_f64(), Some(0.0));
        assert_eq!(body["bags_eth"].as_f64(), Some(0.0));
        assert_eq!(body["port_eth"].as_f64(), Some(0.0));
        assert!(body.get("eth_usd").is_none() || body["eth_usd"].is_null());
        assert!(body.get("port_usd").is_none() || body["port_usd"].is_null());
    }
}
