use crate::config::Config;
use crate::exec::{transfer_native_eth, ExecError};
use crate::rebalance::{rebalance_ctx, spawn_try_rebalance_live, RebalanceGate};
use crate::runtime::{status_word, RuntimeState};
use crate::store::{ClosedTapeRow, PositionRecord, PositionStatus, Store};
use crate::wallet::{GAS_FLOOR_WEI, WalletCard, WalletPool};
use alloy::primitives::{Address, B256, U256};
use axum::{
    extract::{Path, State},
    http::{header, header::AUTHORIZATION, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;

#[derive(Clone)]
pub struct ApiState {
    store: Store,
    runtime: RuntimeState,
    admin_token: String,
    swapper_v4: Address,
    pool: Option<Arc<WalletPool>>,
    cfg: Option<Arc<Config>>,
    rebalance_gate: Option<RebalanceGate>,
}

impl ApiState {
    pub fn new(
        store: Store,
        runtime: RuntimeState,
        admin_token: String,
        swapper_v4: Address,
        pool: Option<Arc<WalletPool>>,
    ) -> Self {
        Self {
            store,
            runtime,
            admin_token,
            swapper_v4,
            pool,
            cfg: None,
            rebalance_gate: None,
        }
    }

    pub fn with_cfg(mut self, cfg: Arc<Config>) -> Self {
        self.cfg = Some(cfg);
        self
    }

    pub fn with_rebalance_gate(mut self, gate: RebalanceGate) -> Self {
        self.rebalance_gate = Some(gate);
        self
    }
}

pub fn router(state: ApiState) -> Router {
    Router::new()
        .route("/", get(dashboard_index))
        .route("/app.js", get(dashboard_js))
        .route("/style.css", get(dashboard_css))
        .route("/health", get(get_health))
        .route("/state", get(get_state))
        .route("/control/arm", post(post_arm))
        .route("/control/disarm", post(post_disarm))
        .route("/control/kill", post(post_kill))
        .route("/control/unkill", post(post_unkill))
        .route("/control/flat", post(post_flat_all))
        .route("/control/size", put(put_size))
        .route("/control/gas", put(put_gas))
        .route("/wallets/:addr", put(put_wallet))
        .route("/wallet/sweep", post(sweep_wallet))
        .route("/positions/:id/flat", post(flatten_position))
        .with_state(state)
}

pub async fn serve(bind: &str, state: ApiState) -> anyhow::Result<()> {
    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router(state)).await?;
    Ok(())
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
    status: String,
    feed_healthy: bool,
    armed: bool,
    killed: bool,
    size_eth: f64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct StateResponse {
    status: String,
    feed_healthy: bool,
    armed: bool,
    killed: bool,
    size_eth: f64,
    gas_gwei: f64,
    last_skip_reason: Option<String>,
    skip_tape: Vec<String>,
    wallets: Vec<WalletCard>,
    today: TodayView,
    open_positions: Vec<PositionView>,
    live_grads: Vec<GradView>,
    recent_tape: Vec<ClosedTapeRow>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct TodayView {
    realized_eth: f64,
    unrealized_eth: f64,
    buys: u32,
    skips: u32,
    detect_to_submit_ms: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct PositionView {
    id: i64,
    token: Address,
    sender: Address,
    entry_price: f64,
    remaining_tokens: f64,
    peak_price: f64,
    last_mark_price: f64,
    opened_at_unix: i64,
    status: String,
    realized_pnl_eth: f64,
    manual_flat_requested: bool,
    metro_peels: u32,
    seatbelt_fired: bool,
    trail_armed: bool,
    unrealized_pnl_eth: f64,
    pnl_pct: f64,
    original_tokens: f64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct GradView {
    token: Address,
    pair: String,
    launched_at: i64,
    phase: String,
    age_secs: i64,
    cache_hit: bool,
}

#[derive(Debug, Deserialize)]
struct PutSizeRequest {
    size_eth: f64,
}

#[derive(Debug, Deserialize)]
struct PutGasRequest {
    gas_gwei: f64,
}

#[derive(Debug, Deserialize)]
struct ToggleRequest {
    enabled: bool,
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
        status: status_word(&snapshot).to_owned(),
        feed_healthy: snapshot.feed_healthy,
        armed: snapshot.armed,
        killed: snapshot.killed,
        size_eth: snapshot.size_eth,
    })
}

async fn get_state(State(state): State<ApiState>) -> Result<Json<StateResponse>, ApiError> {
    if let Some(pool) = state.pool.as_ref() {
        pool.refresh_balances().await;
    }

    let snapshot = state.runtime.snapshot();
    let skips = snapshot.skip_tape.len() as u32;
    let open = state
        .store
        .list_open_positions()
        .await
        .map_err(ApiError::internal)?;
    let today_stats = state
        .store
        .today_fill_stats()
        .await
        .map_err(ApiError::internal)?;
    let recent_tape = state
        .store
        .list_closed_positions(50)
        .await
        .map_err(ApiError::internal)?;

    let unrealized_eth = open
        .iter()
        .map(|position| {
            unrealized(
                position.entry_price,
                position.last_mark_price,
                position.remaining_tokens,
            )
        })
        .sum();

    let seeded: std::collections::HashSet<Address> = state
        .store
        .list_wallets()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .filter(|row| row.seeded)
        .map(|row| row.address)
        .collect();
    let mut wallets = state
        .pool
        .as_ref()
        .map(|pool| pool.cards())
        .unwrap_or_default();
    for card in &mut wallets {
        card.seeded = seeded.contains(&card.address);
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    let live_grads = state
        .runtime
        .list_launches()
        .into_iter()
        .map(|launch| GradView {
            token: launch.snap.token,
            pair: if launch.snap.pair_token.is_zero() {
                "ETH".to_owned()
            } else {
                launch.snap.pair_token.to_string()
            },
            launched_at: launch.launched_at,
            phase: launch.phase.as_str().to_owned(),
            age_secs: (now - launch.launched_at).max(0),
            cache_hit: launch.cache_hit,
        })
        .collect();

    Ok(Json(StateResponse {
        status: status_word(&snapshot).to_owned(),
        feed_healthy: snapshot.feed_healthy,
        armed: snapshot.armed,
        killed: snapshot.killed,
        size_eth: snapshot.size_eth,
        gas_gwei: snapshot.gas_gwei,
        last_skip_reason: snapshot.last_skip_reason,
        skip_tape: snapshot.skip_tape,
        wallets,
        today: TodayView {
            realized_eth: today_stats.realized_eth,
            unrealized_eth,
            buys: today_stats.buys,
            skips,
            detect_to_submit_ms: snapshot.detect_to_submit_ms,
        },
        open_positions: open.into_iter().map(PositionView::from).collect(),
        live_grads,
        recent_tape,
    }))
}

fn pnl_pct(entry: f64, mark: f64) -> f64 {
    if entry.abs() < 1e-18 {
        0.0
    } else {
        (mark - entry) / entry * 100.0
    }
}

fn unrealized(entry: f64, mark: f64, remaining: f64) -> f64 {
    (mark - entry) * remaining
}

async fn post_arm(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    if state.runtime.snapshot().killed {
        return Err(ApiError::conflict("clear kill first"));
    }
    let swappers_missing = match &state.pool {
        None => true,
        Some(pool) => {
            pool.slots.is_empty() || pool.slots.iter().any(|slot| slot.swapper.is_zero())
        }
    };
    if swappers_missing {
        tracing::warn!(role = "exec", "SWAPPER_V4 is unset");
        return Err(ApiError::conflict("SWAPPER_V4 is unset"));
    }
    state.runtime.set_armed(true);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_kill(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state.runtime.set_killed(true);
    state
        .store
        .request_manual_flat_all_open()
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn post_disarm(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state.runtime.set_armed(false);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_unkill(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state.runtime.set_killed(false);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_flat_all(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state
        .store
        .request_manual_flat_all_open()
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_size(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<PutSizeRequest>,
) -> Result<Json<HealthResponse>, ApiError> {
    ensure_admin(&state, &headers)?;
    if !req.size_eth.is_finite() || req.size_eth <= 0.0 {
        return Err(ApiError::bad_request("size_eth must be finite and > 0"));
    }
    state.runtime.set_size_eth(req.size_eth);
    state
        .store
        .save_size_eth(req.size_eth)
        .await
        .map_err(ApiError::internal)?;
    let snapshot = state.runtime.snapshot();
    Ok(Json(HealthResponse {
        status: status_word(&snapshot).to_owned(),
        feed_healthy: snapshot.feed_healthy,
        armed: snapshot.armed,
        killed: snapshot.killed,
        size_eth: snapshot.size_eth,
    }))
}

async fn put_gas(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<PutGasRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    if !req.gas_gwei.is_finite() || req.gas_gwei <= 0.0 {
        return Err(ApiError::bad_request("gas_gwei must be finite and > 0"));
    }
    state.runtime.set_gas_gwei(req.gas_gwei);
    state
        .store
        .save_gas_gwei(req.gas_gwei)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_wallet(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(addr): Path<Address>,
    Json(req): Json<ToggleRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let Some(pool) = state.pool.as_deref() else {
        return Err(ApiError::not_found("wallet not found"));
    };
    if !pool.set_enabled(addr, req.enabled) {
        return Err(ApiError::not_found("wallet not found"));
    }
    Ok(StatusCode::NO_CONTENT)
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
    if req.from == req.to {
        return Err(ApiError::bad_request("same-address"));
    }
    if pool_slot(pool, req.from).is_none() || pool_slot(pool, req.to).is_none() {
        return Err(ApiError::not_found("not-in-pool"));
    }
    let amount_wei = sweep_amount_wei(req.amount_eth)?;
    let balance = pool.balance_wei(req.from).unwrap_or(U256::ZERO);
    if balance < amount_wei + U256::from(GAS_FLOOR_WEI) {
        return Err(ApiError::conflict("gas-floor"));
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
    let gas_gwei = state.runtime.snapshot().gas_gwei;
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
        .runtime
        .record_skip(&format!("sweep {} -> {} {} {tx_hash}", req.from, req.to, req.amount_eth));
    if let (Some(gate), Some(pool), Some(cfg)) = (
        state.rebalance_gate.as_ref(),
        state.pool.as_ref(),
        state.cfg.as_ref(),
    ) {
        spawn_try_rebalance_live(rebalance_ctx(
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
        _other => ApiError::internal("sweep-failed"),
    }
}

fn ensure_admin(state: &ApiState, headers: &HeaderMap) -> Result<(), ApiError> {
    if state.admin_token.trim().is_empty() {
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

impl From<PositionRecord> for PositionView {
    fn from(position: PositionRecord) -> Self {
        let unrealized_pnl_eth = unrealized(
            position.entry_price,
            position.last_mark_price,
            position.remaining_tokens,
        );
        Self {
            id: position.id,
            token: position.token,
            sender: position.sender,
            entry_price: position.entry_price,
            remaining_tokens: position.remaining_tokens,
            peak_price: position.peak_price,
            last_mark_price: position.last_mark_price,
            opened_at_unix: position.opened_at_unix,
            status: match position.status {
                PositionStatus::Open => "open".to_owned(),
                PositionStatus::Closed => "closed".to_owned(),
            },
            realized_pnl_eth: position.realized_pnl_eth,
            manual_flat_requested: position.manual_flat_requested,
            metro_peels: position.metro.metro_peels,
            seatbelt_fired: position.metro.seatbelt_fired_at_unix.is_some(),
            trail_armed: position.metro.seatbelt_fired_at_unix.is_some()
                && position.exit.trailing_enabled,
            unrealized_pnl_eth,
            pnl_pct: pnl_pct(position.entry_price, position.last_mark_price),
            original_tokens: position.original_tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_rpc_cfg;
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
        Router,
    };
    use serde_json::Value;
    use tower::ServiceExt;

    struct TestApp {
        runtime: RuntimeState,
        app: Router,
        pool: Option<Arc<WalletPool>>,
        store: Store,
    }

    fn test_swapper() -> Address {
        "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap()
    }

    fn eth(whole: f64) -> U256 {
        U256::from(((whole * 1e18).round()) as u128)
    }

    impl TestApp {
        async fn new() -> Self {
            Self::with_pool(Arc::new(WalletPool::from_test_slots(1))).await
        }

        async fn with_swapper(swapper_v4: Address) -> Self {
            let store = Store::open_temp().await.unwrap();
            let runtime = RuntimeState::new();
            let app = router(
                ApiState::new(
                    store.clone(),
                    runtime.clone(),
                    String::new(),
                    swapper_v4,
                    None,
                ),
            );
            Self {
                runtime,
                app,
                pool: None,
                store,
            }
        }

        async fn with_pool(pool: Arc<WalletPool>) -> Self {
            let store = Store::open_temp().await.unwrap();
            let runtime = RuntimeState::new();
            let app = router(
                ApiState::new(
                    store.clone(),
                    runtime.clone(),
                    String::new(),
                    test_swapper(),
                    Some(Arc::clone(&pool)),
                ),
            );
            Self {
                runtime,
                app,
                pool: Some(pool),
                store,
            }
        }

        #[allow(dead_code)]
        async fn with_pool_and_cfg(pool: Arc<WalletPool>) -> Self {
            let store = Store::open_temp().await.unwrap();
            let runtime = RuntimeState::new();
            let gate = RebalanceGate::new(tokio::sync::Mutex::new(()));
            let app = router(
                ApiState::new(
                    store.clone(),
                    runtime.clone(),
                    String::new(),
                    test_swapper(),
                    Some(Arc::clone(&pool)),
                )
                    .with_cfg(Arc::new(test_rpc_cfg()))
                    .with_rebalance_gate(gate),
            );
            Self {
                runtime,
                app,
                pool: Some(pool),
                store,
            }
        }
    }

    async fn json_body(response: axum::response::Response) -> Value {
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn sweep_error(app: &Router, body: &str) -> (StatusCode, String) {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/wallet/sweep")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let json = json_body(res).await;
        (status, json["error"].as_str().unwrap_or("").to_owned())
    }

    #[tokio::test]
    async fn boot_disarmed() {
        let fixture = TestApp::new().await;

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = json_body(response).await;
        assert_eq!(body["status"], "FEED DOWN");
        assert_eq!(body["armed"], false);
        assert_eq!(body["killed"], false);
        assert_eq!(body["feed_healthy"], false);
    }

    #[tokio::test]
    async fn arm_without_swapper_returns_409() {
        let fixture = TestApp::with_swapper(Address::ZERO).await;

        let arm = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/arm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(arm.status(), StatusCode::CONFLICT);
        assert!(!fixture.runtime.snapshot().armed);
        let body = json_body(arm).await;
        assert!(body["error"].as_str().unwrap().contains("SWAPPER_V4"));
    }

    #[tokio::test]
    async fn arm_without_pool_returns_409_even_if_swapper_address_set() {
        let fixture = TestApp::with_swapper(test_swapper()).await;
        let arm = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/arm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(arm.status(), StatusCode::CONFLICT);
        assert!(!fixture.runtime.snapshot().armed);
        let body = json_body(arm).await;
        assert!(body["error"].as_str().unwrap().contains("SWAPPER_V4"));
    }

    #[tokio::test]
    async fn state_wallets_include_swapper_fields() {
        let pool = Arc::new(WalletPool::from_test_slots(1));
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;
        let body = json_body(
            fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            body["wallets"][0]["swapper"],
            format!("{:?}", pool.slots[0].swapper)
        );
        assert!(body["wallets"][0].get("swapper_eth").is_some());
        assert_eq!(body["wallets"][0]["swapper_label"], "Grad swapper");
    }

    #[tokio::test]
    async fn arm_and_kill_update_control_flags() {
        let fixture = TestApp::new().await;

        let arm = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/arm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(arm.status(), StatusCode::NO_CONTENT);
        assert!(fixture.runtime.snapshot().armed);
        assert!(!fixture.runtime.snapshot().killed);

        let state = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = json_body(state).await;
        assert_eq!(body["status"], "FEED DOWN");

        let kill = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/kill")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(kill.status(), StatusCode::NO_CONTENT);
        let snap = fixture.runtime.snapshot();
        assert!(!snap.armed);
        assert!(snap.killed);

        let state = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = json_body(state).await;
        assert_eq!(body["status"], "KILLED");
    }

    #[tokio::test]
    async fn killed_with_feed_down_shows_killed_status() {
        let fixture = TestApp::new().await;
        fixture.runtime.set_feed_healthy(false);

        let kill = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/kill")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(kill.status(), StatusCode::NO_CONTENT);

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = json_body(response).await;
        assert_eq!(body["status"], "KILLED");
        assert_eq!(body["feed_healthy"], false);
        assert!(body["killed"].as_bool().unwrap());
    }

    #[tokio::test]
    async fn size_defaults_to_three_milli_eth() {
        let fixture = TestApp::new().await;

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = json_body(response).await;
        assert_eq!(body["size_eth"], Value::from(0.003));
    }

    #[tokio::test]
    async fn state_includes_last_skip_reason_field() {
        let fixture = TestApp::new().await;
        fixture.runtime.record_skip("cap_3");

        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = json_body(response).await;
        assert!(body.get("last_skip_reason").is_some());
        assert_eq!(body["last_skip_reason"], "cap_3");
    }

    #[tokio::test]
    async fn dashboard_serves_pons_grad_title() {
        let fixture = TestApp::new().await;
        let response = fixture
            .app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("pons-grad"));
        assert!(!body.contains("hopper"));
        assert!(!body.contains("GMGN"));
    }

    #[tokio::test]
    async fn disarm_clears_armed_without_kill() {
        let fixture = TestApp::new().await;
        fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/arm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let res = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/disarm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        let snap = fixture.runtime.snapshot();
        assert!(!snap.armed);
        assert!(!snap.killed);
    }

    #[tokio::test]
    async fn unkill_clears_killed_and_does_not_auto_arm() {
        let fixture = TestApp::new().await;
        fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/kill")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let res = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/unkill")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        let snap = fixture.runtime.snapshot();
        assert!(!snap.killed);
        assert!(!snap.armed);
    }

    #[tokio::test]
    async fn put_gas_round_trips_in_state() {
        let fixture = TestApp::new().await;
        let res = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control/gas")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"gas_gwei":0.2}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        let state = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = json_body(state).await;
        assert!((body["gas_gwei"].as_f64().unwrap() - 0.2).abs() < 1e-12);
    }

    #[tokio::test]
    async fn put_size_and_gas_survive_new_runtime_from_store() {
        let fixture = TestApp::new().await;
        let size = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control/size")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"size_eth":0.007}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(size.status(), StatusCode::OK);
        let gas = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/control/gas")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"gas_gwei":0.25}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(gas.status(), StatusCode::NO_CONTENT);

        let defaults = fixture.store.load_operator_defaults().await.unwrap();
        let runtime = RuntimeState::new();
        crate::boot::apply_operator_defaults(&runtime, defaults);
        let snap = runtime.snapshot();
        assert!((snap.size_eth - 0.007).abs() < 1e-12);
        assert!((snap.gas_gwei - 0.25).abs() < 1e-12);
    }

    #[tokio::test]
    async fn put_wallet_enabled_404_when_pool_empty() {
        let fixture = TestApp::new().await;
        let res = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/wallets/0x0000000000000000000000000000000000000001")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"enabled":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn put_wallet_toggles_enabled() {
        let pool = Arc::new(WalletPool::from_test_slots(1));
        let addr = pool.slots[0].wallet.address;
        let fixture = TestApp::with_pool(pool).await;
        let res = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(&format!("/wallets/{addr}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"enabled":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert!(!fixture.pool.as_ref().unwrap().cards()[0].enabled);
    }

    #[tokio::test]
    async fn state_includes_dashboard_fields() {
        let fixture = TestApp::new().await;
        fixture.runtime.set_feed_healthy(true);
        fixture.runtime.record_skip("unarmed");
        let body = json_body(
            fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert!(body.get("wallets").unwrap().is_array());
        assert!(body["today"].get("realized_eth").is_some());
        assert!(body["today"].get("unrealized_eth").is_some());
        assert_eq!(body["today"]["buys"], 0);
        assert_eq!(body["today"]["skips"], 1);
        assert!(body.get("recent_tape").unwrap().is_array());
        assert!(body.get("gas_gwei").is_some());
    }

    #[tokio::test]
    async fn state_live_grad_includes_age_and_cache_hit() {
        use crate::detect::poolkey::LaunchSnapshot;

        let fixture = TestApp::new().await;
        let snap = LaunchSnapshot {
            token: "0x1234567890123456789012345678901234567890"
                .parse()
                .unwrap(),
            curve: "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .unwrap(),
            pair_token: Address::ZERO,
            pool_fee: 0,
            tick_spacing: 60,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        fixture.runtime.insert_launch(snap, now - 10);

        let body = json_body(
            fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let grad = &body["live_grads"][0];
        assert!(grad["age_secs"].as_i64().unwrap() >= 0);
        assert_eq!(grad["cache_hit"], true);
    }

    #[tokio::test]
    async fn state_wallets_include_seeded() {
        let pool = Arc::new(WalletPool::from_test_slots(1));
        let addr = pool.slots[0].wallet.address;
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;

        let body = json_body(
            fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(body["wallets"][0]["seeded"], false);

        fixture.store.mark_wallet_seeded(addr).await.unwrap();

        let body = json_body(
            fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(body["wallets"][0]["seeded"], true);
    }

    #[tokio::test]
    async fn sweep_rejects_non_pool_dest() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = Address::from([0xde; 20]);
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;
        let body = serde_json::json!({
            "from": from,
            "to": to,
            "amount_eth": 0.01,
        });
        let (status, error) = sweep_error(&fixture.app, &body.to_string()).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(error, "not-in-pool");
    }

    #[tokio::test]
    async fn sweep_rejects_same_address() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;
        let body = serde_json::json!({
            "from": from,
            "to": from,
            "amount_eth": 0.01,
        });
        let (status, error) = sweep_error(&fixture.app, &body.to_string()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "same-address");
    }

    #[tokio::test]
    async fn sweep_rejects_sub_wei_amount() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;
        let body = serde_json::json!({
            "from": from,
            "to": to,
            "amount_eth": 1e-19,
        });
        let (status, error) = sweep_error(&fixture.app, &body.to_string()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "amount-invalid");
    }

    #[tokio::test]
    async fn sweep_rejects_gas_floor() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        pool.set_test_balance(0, eth(0.0015));
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;
        let body = serde_json::json!({
            "from": from,
            "to": to,
            "amount_eth": 0.001,
        });
        let (status, error) = sweep_error(&fixture.app, &body.to_string()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error, "gas-floor");
    }

    #[tokio::test]
    async fn sweep_conflicts_when_lock_held() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        let _held = pool.slots[0].send_lock.try_lock_owned().unwrap();
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;
        let body = serde_json::json!({
            "from": from,
            "to": to,
            "amount_eth": 0.01,
        });
        let (status, error) = sweep_error(&fixture.app, &body.to_string()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error, "wallet-busy");
    }

    #[tokio::test]
    async fn sweep_conflicts_when_nonce_stuck() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        pool.slots[0].nonce.mark_stuck(7, None, false);
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;
        let body = serde_json::json!({
            "from": from,
            "to": to,
            "amount_eth": 0.01,
        });
        let (status, error) = sweep_error(&fixture.app, &body.to_string()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error, "nonce-stuck");
    }

    #[tokio::test]
    async fn sweep_conflicts_when_killed() {
        let pool = Arc::new(WalletPool::from_test_slots(2));
        let from = pool.slots[0].wallet.address;
        let to = pool.slots[1].wallet.address;
        let fixture = TestApp::with_pool(Arc::clone(&pool)).await;
        fixture.runtime.set_killed(true);
        let body = serde_json::json!({
            "from": from,
            "to": to,
            "amount_eth": 0.01,
        });
        let (status, error) = sweep_error(&fixture.app, &body.to_string()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error, "killed");
    }

    #[test]
    fn leftover_sweep_exec_error_returns_sweep_failed() {
        let rpc_like = ExecError::pre_broadcast(
            "error sending request for url (https://example.com/v2/secret-key)",
        );
        let err = exec_to_api_error(rpc_like);
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(err.message, "sweep-failed");
        assert!(!err.message.contains("https://"));
        assert!(!err.message.contains("secret-key"));

        let post = ExecError::post_broadcast("transfer receipt: timeout", None);
        let err2 = exec_to_api_error(post);
        assert_eq!(err2.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(err2.message, "sweep-failed");
    }

    #[test]
    fn dashboard_assets_have_gmgn_and_explorer_select() {
        let html = include_str!("static/index.html");
        let js = include_str!("static/app.js");
        let css = include_str!("static/style.css");
        assert!(html.contains("pons-grad"));
        assert!(html.contains("id=\"explorer-select\""));
        assert!(html.contains("id=\"wallet-row\""));
        assert!(html.contains("id=\"today-strip\""));
        assert!(html.contains("id=\"grads-body\""));
        assert!(html.contains("id=\"live-tab-curve\""));
        assert!(html.contains("id=\"live-tab-grads\""));
        assert!(html.contains("id=\"open-row\""));
        assert!(html.contains("id=\"tape-body\""));
        assert!(html.contains("id=\"skip-log\""));
        assert!(html.contains("id=\"toast\""));
        assert!(js.contains("https://gmgn.ai/robinhood/token/"));
        assert!(js.contains("https://robinhoodchain.blockscout.com"));
        assert!(js.contains("https://rh-scan.com"));
        assert!(js.contains("pons_grad_explorer"));
        assert!(js.contains("pons_grad_admin_token"));
        assert!(js.contains("pons_grad_live_tab"));
        assert!(js.contains("No curve launches"));
        assert!(js.contains("No live grads"));
        assert!(js.contains("g.phase === \"curve\""));
        assert!(!js.contains("alert("));
        assert!(css.contains("--accent"));
        assert!(css.contains(".tabs"));
        assert!(!html.contains("Operator console"));
        assert!(js.contains("wallet-seeded"));
        assert!(js.contains("seeded"));
        assert!(js.contains("unseeded"));
        assert!(js.contains("sweep-row"));
        assert!(js.contains("/wallet/sweep"));
        assert!(js.contains("sweepWallet"));
        assert!(js.contains("walletLinks(w.address)"));
        assert!(!js.contains("gmgnToken(w.address)") && !js.contains("gmgn.ai/robinhood/address"));
        assert!(css.contains(".sweep-row"));
        assert!(css.contains(".wallet-seeded"));
    }

    #[test]
    fn dashboard_js_renders_grad_swapper_card() {
        let js = include_str!("static/app.js");
        assert!(js.contains("Grad swapper"));
        assert!(js.contains("Holds the buy float"));
        assert!(!js.contains("Instant swapper"));
        assert!(js.contains("swapper_eth"));
    }

    #[test]
    fn readme_documents_swapper_v4s() {
        let readme = include_str!("../README.md");
        assert!(readme.contains("SWAPPER_V4S"));
        assert!(readme.contains("exclusive"));
    }
}
