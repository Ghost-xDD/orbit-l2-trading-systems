use crate::detect::packs::Pack;
use crate::detect::{OpenerPair, PackId, PackRoster};
use crate::exec::SwapExec;
use crate::feed::{FeedHealth, FeedStatus, LAG_REPLACE_SLOTS};
use crate::follow::{apply_pin, follow_launcher, FollowState, HotRole};
use crate::position::decide::ExitReason;
use crate::position::manager::{flatten_all, flatten_mint};
use crate::runtime::RuntimeState;
use crate::store::{Globals, OpenPosition, Store, TapeRow};
use crate::types::ExitProfile;
use axum::{
    body::Bytes,
    extract::State,
    http::{header, header::AUTHORIZATION, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use solana_sdk::pubkey::Pubkey;
use std::str::FromStr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const GMGN_TOKEN: &str = "https://gmgn.ai/sol/token/";

#[derive(Clone)]
pub struct ApiState {
    store: Store,
    runtime: RuntimeState,
    admin_token: String,
    pending_ttl_secs: i64,
    wallet_sol: Arc<StdMutex<String>>,
    pub(crate) feed_health: Arc<StdMutex<FeedHealth>>,
    wallet_pubkey: Option<String>,
    exec: Option<Arc<dyn SwapExec>>,
    follow: Option<Arc<Mutex<FollowState>>>,
}

impl ApiState {
    pub fn new(store: Store, runtime: RuntimeState, admin_token: String) -> Self {
        Self {
            store,
            runtime,
            admin_token,
            pending_ttl_secs: 120,
            wallet_sol: Arc::new(StdMutex::new("—".into())),
            feed_health: Arc::new(StdMutex::new(FeedHealth::default())),
            wallet_pubkey: None,
            exec: None,
            follow: None,
        }
    }

    pub fn with_wallet_sol(self, wallet_sol: String) -> Self {
        if let Ok(mut slot) = self.wallet_sol.lock() {
            *slot = wallet_sol;
        }
        self
    }

    pub fn with_wallet_sol_cell(mut self, wallet_sol: Arc<StdMutex<String>>) -> Self {
        self.wallet_sol = wallet_sol;
        self
    }

    pub fn wallet_sol_cell(&self) -> Arc<StdMutex<String>> {
        Arc::clone(&self.wallet_sol)
    }

    pub fn with_feed_health_cell(mut self, feed_health: Arc<StdMutex<FeedHealth>>) -> Self {
        self.feed_health = feed_health;
        self
    }

    pub fn feed_health_cell(&self) -> Arc<StdMutex<FeedHealth>> {
        Arc::clone(&self.feed_health)
    }

    pub fn with_wallet_pubkey(mut self, wallet_pubkey: Option<String>) -> Self {
        self.wallet_pubkey = wallet_pubkey;
        self
    }

    pub fn with_follow(mut self, follow: Arc<Mutex<FollowState>>) -> Self {
        self.follow = Some(follow);
        self
    }

    pub fn with_pending_ttl(mut self, pending_ttl_secs: i64) -> Self {
        self.pending_ttl_secs = pending_ttl_secs;
        self
    }

    pub fn with_exec(mut self, exec: Arc<dyn SwapExec>) -> Self {
        self.exec = Some(exec);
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
        .route("/packs", get(get_packs).post(post_packs))
        .route("/control/arm", post(post_arm))
        .route("/control/dry", post(post_dry))
        .route("/control/kill", post(post_kill))
        .route("/control/flat", post(post_flat))
        .route("/control/size", post(post_size))
        .route("/control/tip", post(post_tip))
        .route("/control/pin", post(post_pin))
        .route("/control/follow", post(post_follow))
        .route("/control/exit", post(post_exit))
        .route("/control/retry", post(post_retry))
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

#[derive(Debug, Serialize, Deserialize)]
struct HealthResponse {
    ok: bool,
    status_word: String,
}

#[derive(Debug, Serialize)]
struct StateResponse {
    status_word: String,
    armed: bool,
    dry_run: bool,
    killed: bool,
    buy_sol: f64,
    cap_sol: f64,
    jito_tip_sol: f64,
    jito_tip_routine_sol: f64,
    lane_buy_sol: crate::runtime::LaneBuySol,
    wallet_sol: String,
    wallet_pubkey: Option<String>,
    pin: Option<String>,
    current_launcher: Option<String>,
    last_drain: Option<DrainView>,
    hot_set: Vec<HotView>,
    pending: Vec<HotView>,
    armed_mints: Vec<ArmedView>,
    open_position: Option<OpenView>,
    open_positions: Vec<OpenView>,
    last_ys_slot: Option<u64>,
    last_ys_age_secs: Option<i64>,
    last_ys_slot_age_secs: Option<i64>,
    last_ys_gap: Option<String>,
    last_gap: Option<LastGapView>,
    feed_status: String,
    live_head_slot: Option<u64>,
    endpoint_head_slot: Option<u64>,
    lag_slots: Option<u64>,
    last_stream_activity_age_secs: Option<i64>,
    last_target_signature: Option<String>,
    last_target_slot: Option<u64>,
    reconnects: u64,
    recovery_active: bool,
    recovery_from_slot: Option<u64>,
    recovery_to_slot: Option<u64>,
    recovery_current_slot: Option<u64>,
    priority_depth: usize,
    normal_depth: usize,
    priority_drops: u64,
    normal_drops: u64,
    lane_enabled: LaneEnabledView,
    tape: Vec<TapeView>,
    skips: Vec<TapeView>,
    exit: ExitProfile,
}

#[derive(Debug, Clone, Serialize)]
struct HotView {
    pubkey: String,
    role: String,
    hop_amount_lamports: Option<u64>,
    started_at_unix: i64,
    ttl_remaining_secs: Option<i64>,
}

#[derive(Debug, Serialize)]
struct DrainView {
    pubkey: String,
    hop_amount_lamports: Option<u64>,
    started_at_unix: i64,
}

#[derive(Debug, Serialize)]
struct ArmedView {
    mint: String,
    curve: Option<String>,
    launcher: String,
    ts_unix: i64,
    gmgn: String,
}

#[derive(Debug, Clone, Serialize)]
struct OpenView {
    mint: String,
    pool: String,
    lane: String,
    exit: ExitProfile,
    marks: crate::position::decide::PositionMarks,
}

#[derive(Debug, Clone, Serialize)]
struct LaneEnabledView {
    leftover: bool,
    pack_a: bool,
    pack_b: bool,
}

#[derive(Debug, Clone, Serialize)]
struct TapeView {
    kind: String,
    reason: String,
    mint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ArmRequest {
    armed: bool,
}

#[derive(Debug, Deserialize)]
struct DryRequest {
    dry_run: bool,
}

#[derive(Debug, Deserialize)]
struct KillRequest {
    killed: bool,
}

#[derive(Debug, Default, Deserialize)]
struct FlatRequest {
    mint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SizeRequest {
    #[serde(default)]
    buy_sol: Option<f64>,
    #[serde(default)]
    leftover: Option<f64>,
    #[serde(default)]
    pack_a: Option<f64>,
    #[serde(default)]
    pack_b: Option<f64>,
    #[serde(default)]
    cap_sol: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PacksBody {
    packs: Vec<PackView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PackView {
    id: String,
    #[serde(default)]
    label: String,
    enabled: bool,
    #[serde(default)]
    opener_pairs: Vec<PairView>,
    #[serde(default)]
    grind_wallets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairView {
    a: String,
    b: String,
}

#[derive(Debug, Clone, Serialize)]
struct LastGapView {
    reason: String,
    from_slot: Option<u64>,
    to_slot: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct TipRequest {
    #[serde(default)]
    jito_tip_sol: Option<f64>,
    #[serde(default)]
    jito_tip_routine_sol: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct PinRequest {
    pubkey: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FollowRequest {
    pubkey: String,
}

#[derive(Debug, Deserialize)]
struct RetryRequest {
    mint: String,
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
    Json(HealthResponse {
        ok: true,
        status_word: state.runtime.snapshot().status_word.to_owned(),
    })
}

async fn get_state(State(state): State<ApiState>) -> Result<Json<StateResponse>, ApiError> {
    let snap = state.runtime.snapshot();
    let follow = read_follow(&state).await?;
    let now = unix_now();
    let hot_set: Vec<HotView> = follow
        .hot
        .iter()
        .map(|w| {
            hot_view(
                w.pubkey,
                w.role,
                w.hop_amount_lamports,
                w.started_at_unix,
                now,
                state.pending_ttl_secs,
            )
        })
        .collect();
    let pending: Vec<HotView> = hot_set
        .iter()
        .filter(|h| h.role == "pending")
        .cloned()
        .collect();
    let current_launcher = follow
        .hot
        .iter()
        .filter(|w| w.role == HotRole::Launcher)
        .max_by_key(|w| w.started_at_unix)
        .map(|w| w.pubkey.to_string());
    let last_drain = follow
        .hot
        .iter()
        .filter(|w| w.role == HotRole::Pending)
        .max_by_key(|w| w.started_at_unix)
        .map(|w| DrainView {
            pubkey: w.pubkey.to_string(),
            hop_amount_lamports: w.hop_amount_lamports,
            started_at_unix: w.started_at_unix,
        });
    let pin = snap.pin.or(follow.pin).map(|p| p.to_string());
    let armed_mints = state
        .store
        .load_armed()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|a| {
            let mint = a.mint.to_string();
            ArmedView {
                gmgn: format!("{GMGN_TOKEN}{mint}"),
                mint,
                curve: a.curve.map(|c| c.to_string()),
                launcher: a.launcher.to_string(),
                ts_unix: a.ts_unix,
            }
        })
        .collect();
    let open_positions: Vec<OpenView> = state
        .store
        .load_open_positions()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(OpenView::from)
        .collect();
    let open_position = open_positions.first().cloned();
    let tape_rows = state.store.load_tape().await.map_err(ApiError::internal)?;
    let last_ys_gap = tape_rows
        .iter()
        .rev()
        .find(|t| t.kind == "yellowstone_gap")
        .map(|t| t.reason.clone());
    let tape: Vec<TapeView> = tape_rows.into_iter().map(TapeView::from).collect();
    let skips = tape.iter().filter(|t| t.kind == "skip").cloned().collect();
    let last_ys_slot = state
        .store
        .load_last_ys_slot()
        .await
        .map_err(ApiError::internal)?;
    let last_ys_age_secs = match state
        .store
        .load_last_ys_unix()
        .await
        .map_err(ApiError::internal)?
    {
        Some(ts) => Some(unix_now().saturating_sub(ts)),
        None => None,
    };
    let health = state
        .feed_health
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|e| e.into_inner().clone());
    let last_stream_activity_age_secs = health
        .last_activity_unix
        .map(|ts| unix_now().saturating_sub(ts));
    let roster = state
        .store
        .load_roster()
        .await
        .map_err(ApiError::internal)?;
    let mut lane_enabled = LaneEnabledView {
        leftover: snap.armed,
        pack_a: false,
        pack_b: false,
    };
    for pack in &roster.packs {
        match pack.id {
            PackId::A => lane_enabled.pack_a = pack.enabled,
            PackId::B => lane_enabled.pack_b = pack.enabled,
        }
    }

    Ok(Json(StateResponse {
        status_word: snap.status_word.to_owned(),
        armed: snap.armed,
        dry_run: snap.dry_run,
        killed: snap.killed,
        buy_sol: snap.buy_sol,
        cap_sol: snap.cap_sol,
        jito_tip_sol: snap.jito_tip_sol,
        jito_tip_routine_sol: snap.jito_tip_routine_sol,
        lane_buy_sol: snap.lane_buy_sol,
        wallet_sol: state
            .wallet_sol
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "—".into()),
        wallet_pubkey: state.wallet_pubkey.clone(),
        pin,
        current_launcher,
        last_drain,
        hot_set,
        pending,
        armed_mints,
        open_position,
        open_positions,
        last_ys_slot,
        last_ys_age_secs,
        last_ys_slot_age_secs: last_ys_age_secs,
        last_ys_gap: last_ys_gap.clone(),
        last_gap: last_ys_gap.as_deref().map(parse_last_gap),
        feed_status: feed_status_label(&health).to_owned(),
        live_head_slot: health.live_head_slot,
        endpoint_head_slot: health.endpoint_head_slot,
        lag_slots: health.lag_slots,
        last_stream_activity_age_secs,
        last_target_signature: health.last_target_signature.clone(),
        last_target_slot: health.last_target_slot,
        reconnects: health.reconnects,
        recovery_active: health.recovery_active,
        recovery_from_slot: health.recovery_from,
        recovery_to_slot: health.recovery_to,
        recovery_current_slot: health.recovery_current,
        priority_depth: health.priority_depth,
        normal_depth: health.normal_depth,
        priority_drops: health.priority_drops,
        normal_drops: health.normal_drops,
        lane_enabled,
        tape,
        skips,
        exit: snap.exit,
    }))
}

async fn post_arm(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<ArmRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state.runtime.set_armed(req.armed);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_dry(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<DryRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state.runtime.set_dry_run(req.dry_run);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_kill(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<KillRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    state.runtime.set_killed(req.killed);
    if req.killed {
        if let Some(exec) = state.exec.as_ref() {
            flatten_all(
                &state.store,
                &state.runtime,
                exec.as_ref(),
                ExitReason::Manual,
            )
            .await
            .map_err(ApiError::internal)?;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn post_flat(
    State(state): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let req: FlatRequest = if body.is_empty() {
        FlatRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::bad_request(format!("invalid json: {e}")))?
    };
    let mint = match req.mint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(raw) => Some(
            raw.parse::<Pubkey>()
                .map_err(|_| ApiError::bad_request("invalid mint"))?,
        ),
    };
    state
        .store
        .insert_tape("control", "flat", mint.as_ref())
        .await
        .map_err(ApiError::internal)?;
    if let Some(exec) = state.exec.as_ref() {
        match mint {
            Some(m) => flatten_mint(
                &state.store,
                &state.runtime,
                exec.as_ref(),
                m,
                ExitReason::Manual,
            )
            .await
            .map_err(ApiError::internal)?,
            None => flatten_all(
                &state.store,
                &state.runtime,
                exec.as_ref(),
                ExitReason::Manual,
            )
            .await
            .map_err(ApiError::internal)?,
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn post_size(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<SizeRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let overlay = req.leftover.is_some() || req.pack_a.is_some() || req.pack_b.is_some();
    if overlay {
        let mut lanes = state.runtime.snapshot().lane_buy_sol;
        if let Some(v) = req.leftover {
            validate_positive_finite(v, "leftover")?;
            lanes.leftover = v;
        }
        if let Some(v) = req.pack_a {
            validate_positive_finite(v, "pack_a")?;
            lanes.pack_a = v;
        }
        if let Some(v) = req.pack_b {
            validate_positive_finite(v, "pack_b")?;
            lanes.pack_b = v;
        }
        state.runtime.set_lane_buy_sol(lanes);
    } else if let Some(buy) = req.buy_sol {
        validate_positive_finite(buy, "buy_sol")?;
        state.runtime.set_buy_sol(buy);
    } else {
        return Err(ApiError::bad_request(
            "buy_sol or leftover/pack_a/pack_b required",
        ));
    }
    if let Some(cap) = req.cap_sol {
        validate_positive_finite(cap, "cap_sol")?;
        state.runtime.set_cap_sol(cap);
    }
    persist_globals(&state).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn post_tip(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<TipRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    if req.jito_tip_sol.is_none() && req.jito_tip_routine_sol.is_none() {
        return Err(ApiError::bad_request(
            "jito_tip_sol or jito_tip_routine_sol required",
        ));
    }
    if let Some(tip) = req.jito_tip_sol {
        if !tip.is_finite() || tip < 0.0 {
            return Err(ApiError::bad_request("jito_tip_sol must be finite and ≥ 0"));
        }
        state.runtime.set_tip(tip);
    }
    if let Some(tip) = req.jito_tip_routine_sol {
        if !tip.is_finite() || tip < 0.0 {
            return Err(ApiError::bad_request(
                "jito_tip_routine_sol must be finite and ≥ 0",
            ));
        }
        state.runtime.set_routine_tip(tip);
    }
    persist_globals(&state).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn post_pin(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<PinRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let pin = match req
        .pubkey
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => Some(
            raw.parse::<Pubkey>()
                .map_err(|_| ApiError::bad_request("invalid pin pubkey"))?,
        ),
    };
    let follow = mutate_follow(&state, |follow| {
        apply_pin(follow, pin, unix_now());
    })
    .await?;
    state.runtime.set_pin(follow.pin);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_follow(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<FollowRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let raw = req.pubkey.trim();
    if raw.is_empty() {
        return Err(ApiError::bad_request("follow pubkey required"));
    }
    let pk = raw
        .parse::<Pubkey>()
        .map_err(|_| ApiError::bad_request("invalid follow pubkey"))?;
    let follow = mutate_follow(&state, |follow| {
        follow_launcher(follow, pk, unix_now());
    })
    .await?;
    state.runtime.set_pin(follow.pin);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_exit(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<ExitProfile>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    req.validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    state.runtime.set_exit(req);
    persist_globals(&state).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn post_retry(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<RetryRequest>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let mint = req
        .mint
        .parse::<Pubkey>()
        .map_err(|_| ApiError::bad_request("invalid mint"))?;
    state
        .store
        .clear_attempted(&mint)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Persist roster. Feed stall tick reloads `load_roster()` and resubscribes when
/// the include set changes, so `save_roster` is the account-set bump. No extra
/// RuntimeState flag.
async fn get_packs(State(state): State<ApiState>) -> Result<Json<PacksBody>, ApiError> {
    let roster = state
        .store
        .load_roster()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(packs_body(&roster)))
}

async fn post_packs(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<PacksBody>,
) -> Result<StatusCode, ApiError> {
    ensure_admin(&state, &headers)?;
    let roster = roster_from_body(req)?;
    if enabled_pack_wallet_count(&roster) > 32 {
        return Err(ApiError::bad_request(
            "enabled pack wallets exceed cap of 32",
        ));
    }
    state
        .store
        .save_roster(&roster)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn persist_globals(state: &ApiState) -> Result<(), ApiError> {
    let snap = state.runtime.snapshot();
    state
        .store
        .save_globals(&Globals {
            buy_sol: snap.buy_sol,
            jito_tip_sol: snap.jito_tip_sol,
            exit: snap.exit,
            cap_sol: Some(snap.cap_sol),
            jito_tip_routine_sol: Some(snap.jito_tip_routine_sol),
            leftover_sol: Some(snap.lane_buy_sol.leftover),
            pack_a_sol: Some(snap.lane_buy_sol.pack_a),
            pack_b_sol: Some(snap.lane_buy_sol.pack_b),
        })
        .await
        .map_err(ApiError::internal)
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

fn validate_positive_finite(value: f64, field: &str) -> Result<(), ApiError> {
    if value.is_finite() && value > 0.0 {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "{field} must be finite and > 0"
        )))
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn feed_status_label(health: &FeedHealth) -> &'static str {
    if health.live_head_slot.is_none() {
        return "DEGRADED";
    }
    let lag_ok = health
        .lag_slots
        .map(|lag| lag <= LAG_REPLACE_SLOTS)
        .unwrap_or(true);
    if lag_ok && health.status == FeedStatus::Live {
        "LIVE"
    } else {
        "DEGRADED"
    }
}

async fn read_follow(state: &ApiState) -> Result<FollowState, ApiError> {
    if let Some(live) = &state.follow {
        return Ok(live.lock().await.clone());
    }
    state
        .store
        .load_follow()
        .await
        .map(|(follow, _)| follow)
        .map_err(ApiError::internal)
}

async fn mutate_follow(
    state: &ApiState,
    f: impl FnOnce(&mut FollowState),
) -> Result<FollowState, ApiError> {
    if let Some(live) = &state.follow {
        let mut guard = live.lock().await;
        f(&mut guard);
        state
            .store
            .save_follow(&*guard)
            .await
            .map_err(ApiError::internal)?;
        return Ok(guard.clone());
    }
    let (mut follow, _) = state
        .store
        .load_follow()
        .await
        .map_err(ApiError::internal)?;
    f(&mut follow);
    state
        .store
        .save_follow(&follow)
        .await
        .map_err(ApiError::internal)?;
    Ok(follow)
}

fn hot_view(
    pubkey: Pubkey,
    role: HotRole,
    hop_amount_lamports: Option<u64>,
    started_at_unix: i64,
    now: i64,
    pending_ttl_secs: i64,
) -> HotView {
    let role_str = match role {
        HotRole::Launcher => "launcher",
        HotRole::Pending => "pending",
    };
    let ttl_remaining_secs = match role {
        HotRole::Pending => {
            Some(pending_ttl_secs.saturating_sub(now.saturating_sub(started_at_unix)))
        }
        HotRole::Launcher => None,
    };
    HotView {
        pubkey: pubkey.to_string(),
        role: role_str.to_owned(),
        hop_amount_lamports,
        started_at_unix,
        ttl_remaining_secs,
    }
}

fn pack_id_str(id: PackId) -> &'static str {
    match id {
        PackId::A => "pack_a",
        PackId::B => "pack_b",
    }
}

fn parse_pack_id(raw: &str) -> Result<PackId, ApiError> {
    match raw {
        "pack_a" => Ok(PackId::A),
        "pack_b" => Ok(PackId::B),
        _ => Err(ApiError::bad_request("unknown pack id")),
    }
}

fn pack_label(id: PackId) -> &'static str {
    match id {
        PackId::A => "Pack A",
        PackId::B => "Pack B",
    }
}

fn parse_pubkey(raw: &str, field: &str) -> Result<Pubkey, ApiError> {
    Pubkey::from_str(raw.trim()).map_err(|_| ApiError::bad_request(format!("invalid {field}")))
}

fn packs_body(roster: &PackRoster) -> PacksBody {
    PacksBody {
        packs: roster
            .packs
            .iter()
            .map(|pack| PackView {
                id: pack_id_str(pack.id).to_owned(),
                label: pack_label(pack.id).to_owned(),
                enabled: pack.enabled,
                opener_pairs: pack
                    .opener_pairs
                    .iter()
                    .map(|p| PairView {
                        a: p.a.to_string(),
                        b: p.b.to_string(),
                    })
                    .collect(),
                grind_wallets: pack.grind_wallets.iter().map(|k| k.to_string()).collect(),
            })
            .collect(),
    }
}

fn roster_from_body(body: PacksBody) -> Result<PackRoster, ApiError> {
    let mut packs = Vec::with_capacity(body.packs.len());
    for view in body.packs {
        let id = parse_pack_id(&view.id)?;
        let mut opener_pairs = Vec::new();
        for pair in view.opener_pairs {
            opener_pairs.push(OpenerPair {
                a: parse_pubkey(&pair.a, "opener pair a")?,
                b: parse_pubkey(&pair.b, "opener pair b")?,
            });
        }
        let mut grind_wallets = Vec::new();
        for wallet in view.grind_wallets {
            grind_wallets.push(parse_pubkey(&wallet, "grind wallet")?);
        }
        packs.push(Pack {
            id,
            enabled: view.enabled,
            opener_pairs,
            grind_wallets,
        });
    }
    Ok(PackRoster { packs })
}

fn enabled_pack_wallet_count(roster: &PackRoster) -> usize {
    let mut keys = std::collections::HashSet::new();
    for pack in roster.packs.iter().filter(|p| p.enabled) {
        for pair in &pack.opener_pairs {
            keys.insert(pair.a);
            keys.insert(pair.b);
        }
        for wallet in &pack.grind_wallets {
            keys.insert(*wallet);
        }
    }
    keys.len()
}

fn parse_last_gap(reason: &str) -> LastGapView {
    let range = reason.split_whitespace().next().unwrap_or(reason);
    let mut parts = range.split("..");
    let from_slot = parts.next().and_then(|s| s.parse().ok());
    let to_slot = parts.next().and_then(|s| s.parse().ok());
    LastGapView {
        reason: reason.to_owned(),
        from_slot,
        to_slot,
    }
}

impl From<OpenPosition> for OpenView {
    fn from(pos: OpenPosition) -> Self {
        Self {
            mint: pos.mint.to_string(),
            pool: pos.pool.to_string(),
            lane: pos.lane,
            exit: pos.exit,
            marks: pos.marks,
        }
    }
}

impl From<TapeRow> for TapeView {
    fn from(row: TapeRow) -> Self {
        Self {
            kind: row.kind,
            reason: row.reason,
            mint: row.mint,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::ArmedMint;
    use crate::exec::MockExec;
    use crate::feed::FeedStatus;
    use crate::follow::{seed_launcher, set_pin, FollowState, HotRole, HotWallet};
    use crate::position::decide::PositionMarks;
    use crate::runtime::RuntimeState;
    use crate::store::{OpenPosition, Store, DEFAULT_LANE};
    use crate::types::{exit_profile_for_mode, ExitMode};
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
        Router,
    };
    use serde_json::Value;
    use solana_sdk::pubkey::Pubkey;
    use tower::ServiceExt;

    struct TestApp {
        _file: tempfile::NamedTempFile,
        runtime: RuntimeState,
        store: Store,
        state: ApiState,
        app: Router,
    }

    impl TestApp {
        async fn new(admin_token: &str) -> Self {
            Self::build(admin_token, None, None, None, None).await
        }

        async fn with_exec(admin_token: &str, exec: Arc<dyn SwapExec>) -> Self {
            Self::build(admin_token, Some(exec), None, None, None).await
        }

        async fn with_wallet_pubkey(admin_token: &str, wallet_pubkey: String) -> Self {
            Self::build(admin_token, None, Some(wallet_pubkey), None, None).await
        }

        async fn with_wallet_sol_cell(
            admin_token: &str,
            cell: std::sync::Arc<std::sync::Mutex<String>>,
        ) -> Self {
            Self::build(admin_token, None, None, None, Some(cell)).await
        }

        async fn with_live_follow(admin_token: &str, follow: Arc<Mutex<FollowState>>) -> Self {
            Self::build(admin_token, None, None, Some(follow), None).await
        }

        async fn build(
            admin_token: &str,
            exec: Option<Arc<dyn SwapExec>>,
            wallet_pubkey: Option<String>,
            follow: Option<Arc<Mutex<FollowState>>>,
            wallet_sol: Option<std::sync::Arc<std::sync::Mutex<String>>>,
        ) -> Self {
            let file = tempfile::NamedTempFile::new().unwrap();
            let url = format!("sqlite://{}", file.path().display());
            let store = Store::open(&url).await.unwrap();
            let runtime = RuntimeState::boot(0.05, 0.001);
            let mut state = ApiState::new(store.clone(), runtime.clone(), admin_token.to_owned());
            if let Some(exec) = exec {
                state = state.with_exec(exec);
            }
            if let Some(wallet_pubkey) = wallet_pubkey {
                state = state.with_wallet_pubkey(Some(wallet_pubkey));
            }
            if let Some(wallet_sol) = wallet_sol {
                state = state.with_wallet_sol_cell(wallet_sol);
            }
            if let Some(follow) = follow {
                state = state.with_follow(follow);
            }
            let app = router(state.clone());
            Self {
                _file: file,
                runtime,
                store,
                state,
                app,
            }
        }

        async fn oneshot(&self, request: Request<Body>) -> axum::http::Response<Body> {
            self.app.clone().oneshot(request).await.unwrap()
        }
    }

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn json_body(value: &Value) -> Body {
        Body::from(serde_json::to_vec(value).unwrap())
    }

    fn bearer(token: &str) -> String {
        format!("Bearer {token}")
    }

    async fn body_text(response: axum::http::Response<Body>) -> String {
        String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    }

    async fn body_json(response: axum::http::Response<Body>) -> Value {
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn index_contains_baton_not_desk_hopper() {
        let fixture = TestApp::new("secret").await;
        let response = fixture
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("baton"), "{body}");
        assert!(!body.contains("desk-hopper"), "{body}");
    }

    #[tokio::test]
    async fn boot_state_is_disarmed_and_dry_run() {
        let fixture = TestApp::new("secret").await;
        let response = fixture
            .oneshot(
                Request::builder()
                    .uri("/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["status_word"], "DISARMED");
        assert_eq!(body["dry_run"], true);
        assert_eq!(body["armed"], false);
        assert_eq!(body["killed"], false);
        assert!((body["buy_sol"].as_f64().unwrap() - 0.05).abs() < 1e-12);
        assert!((body["cap_sol"].as_f64().unwrap() - 0.15).abs() < 1e-12);
        assert!((body["jito_tip_sol"].as_f64().unwrap() - 0.001).abs() < 1e-12);
        assert!((body["jito_tip_routine_sol"].as_f64().unwrap() - 0.0001).abs() < 1e-12);
        assert!((body["lane_buy_sol"]["leftover"].as_f64().unwrap() - 0.05).abs() < 1e-12);
        assert!((body["lane_buy_sol"]["pack_a"].as_f64().unwrap() - 0.05).abs() < 1e-12);
        assert!((body["lane_buy_sol"]["pack_b"].as_f64().unwrap() - 0.05).abs() < 1e-12);
        assert_eq!(body["wallet_sol"], "—");
        assert!(body["wallet_pubkey"].is_null());
    }

    #[tokio::test]
    async fn arm_without_bearer_is_401() {
        let fixture = TestApp::new("secret").await;
        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/arm")
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "armed": true })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(!fixture.runtime.snapshot().armed);
    }

    #[tokio::test]
    async fn bearer_arm_size_pin_and_exit_round_trip() {
        let fixture = TestApp::new("secret").await;
        let pin = pk(7);

        let boot = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert!((boot["buy_sol"].as_f64().unwrap() - 0.05).abs() < 1e-12);

        let arm = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/arm")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "armed": true })))
                    .unwrap(),
            )
            .await;
        assert_eq!(arm.status(), StatusCode::NO_CONTENT);
        assert!(fixture.runtime.snapshot().armed);

        let pin_ok = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/pin")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "pubkey": pin.to_string() })))
                    .unwrap(),
            )
            .await;
        assert_eq!(pin_ok.status(), StatusCode::NO_CONTENT);
        assert_eq!(fixture.runtime.snapshot().pin, Some(pin));
        let (follow_after_pin, stored_pin) = fixture.store.load_follow().await.unwrap();
        assert_eq!(stored_pin, Some(pin));
        assert!(follow_after_pin
            .hot
            .iter()
            .any(|h| h.pubkey == pin && h.role == HotRole::Launcher));

        let mut exit = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        exit.max_hold_secs = Some(7200);
        let exit_ok = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/exit")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::to_value(&exit).unwrap()))
                    .unwrap(),
            )
            .await;
        assert_eq!(exit_ok.status(), StatusCode::NO_CONTENT);
        assert_eq!(fixture.runtime.snapshot().exit, exit);

        let state = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert_eq!(state["status_word"], "DRY");
        assert_eq!(state["armed"], true);
        assert_eq!(state["dry_run"], true);
        assert_eq!(state["pin"], pin.to_string());
        assert_eq!(state["exit"]["max_hold_secs"], 7200);

        let unpin = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/pin")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "pubkey": null })))
                    .unwrap(),
            )
            .await;
        assert_eq!(unpin.status(), StatusCode::NO_CONTENT);
        assert!(fixture.runtime.snapshot().pin.is_none());
        let (follow_after_unpin, stored_pin) = fixture.store.load_follow().await.unwrap();
        assert!(stored_pin.is_none());
        assert!(follow_after_unpin
            .hot
            .iter()
            .any(|h| h.pubkey == pin && h.role == HotRole::Launcher));
    }

    #[tokio::test]
    async fn state_exposes_wallet_pubkey() {
        let pk = pk(3).to_string();
        let fixture = TestApp::with_wallet_pubkey("secret", pk.clone()).await;
        let body = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert_eq!(body["wallet_pubkey"], pk);
    }

    #[tokio::test]
    async fn state_wallet_sol_follows_shared_cell() {
        let cell = std::sync::Arc::new(std::sync::Mutex::new("—".to_string()));
        let fixture = TestApp::with_wallet_sol_cell("secret", std::sync::Arc::clone(&cell)).await;
        *cell.lock().expect("wallet sol cell") = "1.2500".into();
        let body = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert_eq!(body["wallet_sol"], "1.2500");
    }

    #[tokio::test]
    async fn follow_sets_current_launcher_and_clears_pin() {
        let fixture = TestApp::new("secret").await;
        let old = pk(1);
        let next = pk(9);
        let mut follow = seed_launcher(old, 1);
        set_pin(&mut follow, Some(old));
        fixture.store.save_follow(&follow).await.unwrap();
        fixture.runtime.set_pin(Some(old));

        let ok = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/follow")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(
                        &serde_json::json!({ "pubkey": next.to_string() }),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(ok.status(), StatusCode::NO_CONTENT);
        assert!(fixture.runtime.snapshot().pin.is_none());
        let (loaded, stored_pin) = fixture.store.load_follow().await.unwrap();
        assert!(stored_pin.is_none());
        assert_eq!(loaded.hot.len(), 1);
        assert!(loaded
            .hot
            .iter()
            .any(|h| h.pubkey == next && h.role == HotRole::Launcher));
        assert!(!loaded.hot.iter().any(|h| h.pubkey == old));
        let state = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert_eq!(state["current_launcher"], next.to_string());
        assert!(state["pin"].is_null());
    }

    #[tokio::test]
    async fn follow_writes_shared_mutex() {
        let old = pk(1);
        let next = pk(4);
        let live = Arc::new(Mutex::new(seed_launcher(old, 1)));
        let fixture = TestApp::with_live_follow("secret", Arc::clone(&live)).await;
        fixture
            .store
            .save_follow(&seed_launcher(old, 1))
            .await
            .unwrap();

        let ok = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/follow")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(
                        &serde_json::json!({ "pubkey": next.to_string() }),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(ok.status(), StatusCode::NO_CONTENT);
        let guard = live.lock().await;
        assert!(guard.pin.is_none());
        assert!(guard
            .hot
            .iter()
            .any(|h| h.pubkey == next && h.role == HotRole::Launcher));
        assert!(!guard.hot.iter().any(|h| h.pubkey == old));
    }

    #[tokio::test]
    async fn size_tip_exit_persist_in_globals_and_boot_stays_disarmed() {
        let fixture = TestApp::new("secret").await;
        let size = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/size")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "buy_sol": 1.0 })))
                    .unwrap(),
            )
            .await;
        assert_eq!(size.status(), StatusCode::NO_CONTENT);
        let tip = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/tip")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "jito_tip_sol": 0.002 })))
                    .unwrap(),
            )
            .await;
        assert_eq!(tip.status(), StatusCode::NO_CONTENT);
        let mut exit = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        exit.max_hold_secs = Some(7200);
        let exit_ok = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/exit")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::to_value(&exit).unwrap()))
                    .unwrap(),
            )
            .await;
        assert_eq!(exit_ok.status(), StatusCode::NO_CONTENT);

        let g = fixture
            .store
            .load_globals()
            .await
            .unwrap()
            .expect("globals");
        assert!((g.buy_sol - 1.0).abs() < 1e-12);
        assert!((g.jito_tip_sol - 0.002).abs() < 1e-12);
        assert_eq!(g.exit.max_hold_secs, Some(7200));

        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_buy_sol(g.buy_sol);
        rt.set_tip(g.jito_tip_sol);
        rt.set_exit(g.exit);
        let snap = rt.snapshot();
        assert!(!snap.armed);
        assert!(snap.dry_run);
        assert_eq!(snap.status_word, "DISARMED");
        assert!((snap.buy_sol - 1.0).abs() < 1e-12);
        assert!((snap.jito_tip_sol - 0.002).abs() < 1e-12);
    }

    #[tokio::test]
    async fn set_routine_tip_round_trips_on_state() {
        let fixture = TestApp::new("secret").await;
        let tip = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/tip")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(
                        &serde_json::json!({ "jito_tip_routine_sol": 0.0004 }),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(tip.status(), StatusCode::NO_CONTENT);
        assert!((fixture.runtime.snapshot().jito_tip_routine_sol - 0.0004).abs() < 1e-12);
        let body = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert!((body["jito_tip_routine_sol"].as_f64().unwrap() - 0.0004).abs() < 1e-12);
        assert!((body["jito_tip_sol"].as_f64().unwrap() - 0.001).abs() < 1e-12);
    }

    #[tokio::test]
    async fn invalid_exit_is_400_and_does_not_persist() {
        let fixture = TestApp::new("secret").await;
        let before = fixture.runtime.snapshot().exit.clone();
        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/exit")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({
                        "tp_legs": [{"sell_pct": 70.0, "trigger_pct": 15.0}],
                        "trailing_enabled": true,
                        "trail_pct": 25.0,
                        "max_hold_secs": 3600,
                        "hard_stop_pct": 35.0,
                        "metro_secs": 20,
                        "metro_sell_pct": 15.0,
                        "metro_max_peels": 7
                    })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(fixture.runtime.snapshot().exit, before);
    }

    #[tokio::test]
    async fn retry_clears_already_attempted() {
        let fixture = TestApp::new("secret").await;
        let mint = pk(9);
        fixture
            .store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();
        fixture.store.mark_attempted(&mint).await.unwrap();
        assert!(fixture.store.is_attempted(&mint).await.unwrap());

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/retry")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "mint": mint.to_string() })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(!fixture.store.is_attempted(&mint).await.unwrap());
    }

    #[tokio::test]
    async fn state_exposes_hot_set_armed_gmgn_open_and_tape() {
        let fixture = TestApp::new("secret").await;
        let launcher = pk(1);
        let pending = pk(2);
        let mint = pk(9);
        let mut follow = seed_launcher(launcher, 100);
        follow.hot.push(HotWallet {
            pubkey: pending,
            role: HotRole::Pending,
            hop_amount_lamports: Some(50_000_000_000),
            started_at_unix: 101,
        });
        set_pin(&mut follow, Some(launcher));
        fixture.store.save_follow(&follow).await.unwrap();
        fixture.runtime.set_pin(Some(launcher));
        fixture
            .store
            .upsert_armed(&ArmedMint {
                mint,
                curve: Some(pk(8)),
                launcher,
                ts_unix: 200,
            })
            .await
            .unwrap();
        fixture
            .store
            .insert_tape("skip", "would_buy", Some(&mint))
            .await
            .unwrap();

        let body = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert_eq!(body["current_launcher"], launcher.to_string());
        assert_eq!(body["pin"], launcher.to_string());
        assert_eq!(body["last_drain"]["pubkey"], pending.to_string());
        let gmgn = format!("https://gmgn.ai/sol/token/{mint}");
        assert_eq!(body["armed_mints"][0]["gmgn"], gmgn);
        assert_eq!(body["armed_mints"][0]["mint"], mint.to_string());
        assert!(body["tape"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["reason"] == "would_buy" && row["kind"] == "skip" }));
        assert!(body["skips"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["reason"] == "would_buy" }));
        assert!(body["open_position"].is_null());
    }

    #[tokio::test]
    async fn static_and_health_routes_ok() {
        let fixture = TestApp::new("secret").await;
        for uri in ["/app.js", "/style.css", "/health"] {
            let response = fixture
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
        }
        let js = body_text(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/app.js")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert!(js.contains("/control/arm"));
        assert!(js.contains("/control/flat"));
        assert!(js.contains("mint"));
        assert!(js.contains("gmgn.ai/sol/token/"));
        assert!(!js.contains("desk-hopper"));
        assert!(
            js.contains("function onHeaderSize"),
            "header Size SOL must post buy_sol only"
        );
        assert!(
            js.contains("function onLaneSize"),
            "lane sizes must post leftover/pack overlays without clobbering header"
        );
        assert!(
            js.contains(r#"$("buy-sol").addEventListener("change", onHeaderSize)"#),
            "{js}"
        );
        assert!(
            js.contains(r#"$("lane-leftover-size").addEventListener("change", onLaneSize)"#),
            "{js}"
        );
        assert!(
            !js.contains("tp1_timeout_secs: null"),
            "Save knobs must not wipe the 45s safety timeout"
        );
        let html = body_text(
            fixture
                .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
                .await,
        )
        .await;
        assert!(html.contains("Close"), "{html}");
        assert!(
            html.contains("id=\"packs-panel\"") || html.contains("id=\"packs\""),
            "{html}"
        );
        assert!(html.contains("value=\"0.05\""), "{html}");
        assert!(!html.contains("value=\"0.5\""), "{html}");
        assert!(html.contains("id=\"wallet-pk\""), "{html}");
        assert!(html.contains("id=\"follow-save\""), "{html}");
        assert!(js.contains("/control/follow"), "{js}");
        let css = body_text(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/style.css")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        assert!(
            css.contains("grid-template-columns: auto auto auto 1fr"),
            "topbar must keep YS + Kill/Flatten on one row, got {css}"
        );
    }

    fn open_bag(mint: Pubkey, pool: Pubkey) -> OpenPosition {
        OpenPosition {
            mint,
            pool,
            exit: exit_profile_for_mode(ExitMode::Metronome).unwrap(),
            token_decimals: 6,
            marks: PositionMarks {
                entry_price: 1.0,
                mark_price: 1.0,
                peak_price: 1.0,
                opened_at_unix: 1,
                now_unix: 1,
                original_tokens: 100.0,
                remaining_tokens: 100.0,
                legs_fired: vec![false],
                seatbelt_fired_at_unix: None,
                metro_peels: 0,
                last_metro_at_unix: None,
                metro_high: None,
                runner_tokens: None,
            },
            lane: DEFAULT_LANE.to_string(),
        }
    }

    async fn seed_two_bags(store: &Store) -> (Pubkey, Pubkey) {
        let mint_a = pk(1);
        let mint_b = pk(2);
        store
            .save_position(&open_bag(mint_a, pk(11)))
            .await
            .unwrap();
        store
            .save_position(&open_bag(mint_b, pk(12)))
            .await
            .unwrap();
        (mint_a, mint_b)
    }

    #[tokio::test]
    async fn post_flat_mint_a_closes_only_a() {
        let exec = Arc::new(MockExec {
            mark: 1.0,
            ..MockExec::default()
        });
        let fixture = TestApp::with_exec("secret", exec.clone()).await;
        fixture.runtime.set_dry_run(false);
        let (mint_a, mint_b) = seed_two_bags(&fixture.store).await;

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/flat")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(
                        &serde_json::json!({ "mint": mint_a.to_string() }),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 1);
        assert_eq!(sells[0].1, mint_a);
        let opens = fixture.store.load_open_positions().await.unwrap();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].mint, mint_b);
    }

    #[tokio::test]
    async fn post_flat_null_mint_closes_both() {
        let exec = Arc::new(MockExec {
            mark: 1.0,
            ..MockExec::default()
        });
        let fixture = TestApp::with_exec("secret", exec.clone()).await;
        fixture.runtime.set_dry_run(false);
        let (mint_a, mint_b) = seed_two_bags(&fixture.store).await;

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/flat")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "mint": null })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 2);
        let sold: Vec<_> = sells.iter().map(|s| s.1).collect();
        assert!(sold.contains(&mint_a) && sold.contains(&mint_b));
        assert!(fixture
            .store
            .load_open_positions()
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn post_flat_mint_a_second_time_is_noop() {
        let exec = Arc::new(MockExec {
            mark: 1.0,
            ..MockExec::default()
        });
        let fixture = TestApp::with_exec("secret", exec.clone()).await;
        fixture.runtime.set_dry_run(false);
        let (mint_a, mint_b) = seed_two_bags(&fixture.store).await;

        for _ in 0..2 {
            let response = fixture
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/control/flat")
                        .header("authorization", bearer("secret"))
                        .header("content-type", "application/json")
                        .body(json_body(
                            &serde_json::json!({ "mint": mint_a.to_string() }),
                        ))
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 1, "second flat of A must not sell again");
        let opens = fixture.store.load_open_positions().await.unwrap();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].mint, mint_b);
    }

    #[tokio::test]
    async fn post_flat_dry_run_does_not_call_sell() {
        let exec = Arc::new(MockExec {
            mark: 1.0,
            ..MockExec::default()
        });
        let fixture = TestApp::with_exec("secret", exec.clone()).await;
        assert!(fixture.runtime.snapshot().dry_run);
        let (_mint_a, _mint_b) = seed_two_bags(&fixture.store).await;

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/flat")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "mint": null })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(
            exec.sell_calls.lock().unwrap().is_empty(),
            "dry-run must not call exec.sell"
        );
        let tape = fixture.store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.kind == "flat" || t.reason == "flat"),
            "expected flat tape, got {tape:?}"
        );
        assert!(
            tape.iter()
                .any(|t| t.kind == "would_sell" || t.reason == "would_sell"),
            "expected would_sell tape, got {tape:?}"
        );
    }

    #[tokio::test]
    async fn post_kill_sets_killed_and_flattens_all() {
        let exec = Arc::new(MockExec {
            mark: 1.0,
            ..MockExec::default()
        });
        let fixture = TestApp::with_exec("secret", exec.clone()).await;
        fixture.runtime.set_dry_run(false);
        let (mint_a, mint_b) = seed_two_bags(&fixture.store).await;

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/kill")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&serde_json::json!({ "killed": true })))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(fixture.runtime.snapshot().killed);
        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 2, "kill must flatten_all");
        let sold: Vec<_> = sells.iter().map(|s| s.1).collect();
        assert!(sold.contains(&mint_a) && sold.contains(&mint_b));
        assert!(fixture
            .store
            .load_open_positions()
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn state_exposes_open_positions_and_ys_health() {
        let fixture = TestApp::new("secret").await;
        let (mint_a, mint_b) = seed_two_bags(&fixture.store).await;
        fixture.store.save_last_ys_slot(42).await.unwrap();
        fixture
            .store
            .insert_tape("yellowstone_gap", "10..20 5000ms", None)
            .await
            .unwrap();

        let body = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        let opens = body["open_positions"].as_array().expect("open_positions");
        assert_eq!(opens.len(), 2);
        let mints: Vec<_> = opens
            .iter()
            .map(|row| row["mint"].as_str().unwrap().to_string())
            .collect();
        assert!(mints.contains(&mint_a.to_string()));
        assert!(mints.contains(&mint_b.to_string()));
        assert!(opens.iter().all(|row| row.get("lane").is_some()));
        assert_eq!(body["last_ys_slot"], 42);
        assert!(
            body["last_ys_age_secs"].as_i64().is_some()
                || body["last_ys_age_secs"].as_f64().is_some()
        );
        assert!(
            body["last_ys_gap"].as_str().unwrap().contains("10..20"),
            "{}",
            body["last_ys_gap"]
        );
    }

    async fn get_state(fixture: &TestApp) -> serde_json::Value {
        body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/state")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await
    }

    #[tokio::test]
    async fn state_exposes_live_feed_health() {
        let fixture = TestApp::new("secret").await;
        let empty = get_state(&fixture).await;
        assert_eq!(empty["feed_status"], "DEGRADED");

        // if TestApp cannot inject health, set the cell after construction
        {
            let mut h = fixture.state.feed_health.lock().unwrap();
            h.status = FeedStatus::Degraded;
            h.live_head_slot = Some(10);
            h.endpoint_head_slot = Some(20);
            h.lag_slots = Some(10);
            h.reconnects = 3;
            h.recovery_active = true;
            h.recovery_from = Some(1);
            h.recovery_to = Some(33);
            h.priority_drops = 2;
        }
        let body = get_state(&fixture).await;
        assert_eq!(body["feed_status"], "DEGRADED");
        assert_eq!(body["live_head_slot"], 10);
        assert_eq!(body["endpoint_head_slot"], 20);
        assert_eq!(body["lag_slots"], 10);
        assert_eq!(body["reconnects"], 3);
        assert_eq!(body["recovery_active"], true);
        assert_eq!(body["recovery_from_slot"], 1);
        assert_eq!(body["recovery_to_slot"], 33);
        assert_eq!(body["priority_drops"], 2);

        {
            let mut h = fixture.state.feed_health.lock().unwrap();
            h.status = FeedStatus::Live;
            h.live_head_slot = Some(42);
            h.lag_slots = Some(4);
        }
        let live = get_state(&fixture).await;
        assert_eq!(live["feed_status"], "LIVE");
    }

    #[tokio::test]
    async fn packs_get_seeded_and_post_saves_roster() {
        let fixture = TestApp::new("secret").await;
        let got = body_json(
            fixture
                .oneshot(
                    Request::builder()
                        .uri("/packs")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await,
        )
        .await;
        let packs = got["packs"].as_array().expect("packs");
        assert!(packs.iter().any(|p| p["id"] == "pack_a"));
        assert!(packs.iter().any(|p| p["id"] == "pack_b"));
        assert!(packs.iter().all(|p| p["enabled"] == true));

        let mut posted = got.clone();
        for pack in posted["packs"].as_array_mut().unwrap() {
            if pack["id"] == "pack_a" {
                pack["enabled"] = serde_json::json!(false);
            }
        }
        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/packs")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(json_body(&posted))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let roster = fixture.store.load_roster().await.unwrap();
        let pack_a = roster
            .packs
            .iter()
            .find(|p| matches!(p.id, crate::detect::PackId::A))
            .expect("pack_a");
        assert!(!pack_a.enabled);
    }

    #[tokio::test]
    async fn post_flat_empty_body_flattens_all() {
        let exec = Arc::new(MockExec {
            mark: 1.0,
            ..MockExec::default()
        });
        let fixture = TestApp::with_exec("secret", exec.clone()).await;
        fixture.runtime.set_dry_run(false);
        let (mint_a, mint_b) = seed_two_bags(&fixture.store).await;

        let response = fixture
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/control/flat")
                    .header("authorization", bearer("secret"))
                    .header("content-type", "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 2);
        let sold: Vec<_> = sells.iter().map(|s| s.1).collect();
        assert!(sold.contains(&mint_a) && sold.contains(&mint_b));
        assert!(fixture
            .store
            .load_open_positions()
            .await
            .unwrap()
            .is_empty());
    }
}
