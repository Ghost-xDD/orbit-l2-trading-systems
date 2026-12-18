use crate::config::Config;
use crate::detect::{
    decode_instant_launch, decode_pons_v1_token_launched, pons_v1_buy_allowed,
    resolve_instant_launch, AttemptDedup, DumpBurst, InstantResolve, PonsV1Launch,
};
use crate::exec::{ExecError, ExecFill, ExecSendLock, V3Route, WalletPool};
use crate::nonce::NonceManager;
use crate::position::spawn_manager;
use crate::runtime::RuntimeState;
use crate::store::{FillSide, NewFill, NewPosition, PositionStatus, Store};
use crate::types::Venue;
use crate::wallet::HotWallet;
use crate::watcher::LaunchSignal;
use alloy::primitives::{keccak256, Address, B256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::sol;
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;
use tokio::time::{sleep, timeout, Duration};

sol! {
    #[sol(rpc)]
    contract IERC20Symbol {
        function symbol() external view returns (string);
    }
}

#[derive(Clone)]
pub struct TradeContext {
    pub cfg: Arc<Config>,
    pub runtime: RuntimeState,
    pub store: Store,
    pub wallet: Arc<HotWallet>,
    pub nonce: Arc<NonceManager>,
    pub send_lock: ExecSendLock,
    pub pool: Arc<WalletPool>,
    pub attempt_dedup: Arc<AttemptDedup>,
}

impl TradeContext {
    pub fn new(
        cfg: Arc<Config>,
        runtime: RuntimeState,
        store: Store,
        wallet: Arc<HotWallet>,
        nonce: Arc<NonceManager>,
        send_lock: ExecSendLock,
        pool: Arc<WalletPool>,
        attempt_dedup: Arc<AttemptDedup>,
    ) -> Self {
        Self {
            cfg,
            runtime,
            store,
            wallet,
            nonce,
            send_lock,
            pool,
            attempt_dedup,
        }
    }
}

pub async fn handle_launch(_signal: LaunchSignal, _ctx: TradeContext) -> Result<()> {
    let snapshot = _ctx.runtime.snapshot();
    if !snapshot.armed || snapshot.killed {
        return Ok(());
    }
    let hopper_cfg = snapshot
        .hoppers
        .get(&_signal.hopper)
        .cloned()
        .unwrap_or_else(|| {
            let unix = _signal
                .tx
                .timestamp
                .map(|ts| ts as i64)
                .unwrap_or_else(|| Utc::now().timestamp());
            crate::types::HopperConfig {
                address: _signal.hopper,
                enabled: true,
                buy_weth: snapshot.defaults.buy_weth,
                gas_gwei: None,
                mode: crate::types::ExitMode::Hybrid,
                exit: snapshot.defaults.exit.clone(),
                source: crate::types::HopperSource::Native,
                last_seen_unix: unix,
                last_launch: None,
            }
        });
    if !hopper_cfg.enabled {
        return Ok(());
    }
    if _ctx.store.list_open_positions().await?.len() >= 3 {
        tracing::info!(hopper = %_signal.hopper, "skip buy: open position cap reached");
        return Ok(());
    }

    let buy_weth = if hopper_cfg.buy_weth > 0.0 {
        hopper_cfg.buy_weth
    } else {
        snapshot.defaults.buy_weth
    };
    let gas_gwei = hopper_cfg.gas_gwei.unwrap_or(snapshot.defaults.gas_gwei);
    let exit = hopper_cfg.exit.clone();
    exit.validate()?;
    ensure!(buy_weth > 0.0, "buy_weth must be > 0");
    ensure!(gas_gwei > 0.0, "gas_gwei must be > 0");
    let eth_wei = eth_to_wei(buy_weth)?;

    match _signal.venue {
        Venue::PonsV2 => {
            watched_not_bought(&_ctx.store, _signal.hopper, _signal.tx.tx_hash).await?;
            Ok(())
        }
        Venue::Instant => {
            let rpc = crate::wallet::exec_rpc_url(_ctx.cfg.as_ref())?;
            let launch = match decode_instant_launch(
                &_signal.tx,
                _ctx.cfg.liquidity_launcher,
                _ctx.cfg.instant_strategy,
            ) {
                Some(launch) => launch,
                None => {
                    let Some(launch) = resolve_instant_launch(
                        rpc,
                        &_signal.tx,
                        _ctx.cfg.pool_manager,
                        _ctx.cfg.liquidity_launcher,
                        _ctx.cfg.instant_strategy,
                    )
                    .await?
                    else {
                        return Ok(());
                    };
                    launch
                }
            };
            let decoded_at = Instant::now();
            match buy_with_attempt_dedup(
                Venue::Instant,
                launch.token,
                _signal.hopper,
                _ctx.attempt_dedup.as_ref(),
                || async { execute_instant_buy(&_ctx, &launch, eth_wei, gas_gwei).await },
            )
            .await
            {
                Ok(Some(fill)) => {
                    let launcher_block = fetch_tx_block_number(rpc, launch.launcher_tx).await;
                    persist_entry(
                        &_ctx,
                        &_signal,
                        launch.token,
                        Venue::Instant,
                        launch.pool_id.to_string(),
                        serde_json::to_string(&launch.pool_key)?,
                        exit,
                        fill,
                        Some(EntryTiming {
                            decoded_at,
                            decode: match launch.resolved_from {
                                InstantResolve::Calldata => "calldata",
                                InstantResolve::Receipt => "receipt",
                            },
                            launcher_block,
                        }),
                    )
                    .await
                }
                Ok(None) => Ok(()),
                Err(error) => {
                    _ctx.store.increment_buy_fails(&today_utc()).await?;
                    Err(error.into())
                }
            }
        }
        Venue::PonsV1 => {
            let rpc = crate::wallet::exec_rpc_url(_ctx.cfg.as_ref())?;
            let Some(launch) =
                resolve_pons_v1_launch(rpc, &_signal.tx, _ctx.cfg.pons_v1_factory).await?
            else {
                return Ok(());
            };
            let result: std::result::Result<Option<(V3Route, ExecFill)>, ExecError> =
                buy_with_attempt_dedup(
                    Venue::PonsV1,
                    launch.token,
                    _signal.hopper,
                    _ctx.attempt_dedup.as_ref(),
                    || async {
                        wait_until_pons_v1_allowed(rpc, launch.launch_block)
                            .await
                            .map_err(|error| ExecError::pre_broadcast(error.to_string()))?;
                        let route = crate::exec::resolve_pool(
                            _ctx.cfg.as_ref(),
                            _ctx.wallet.as_ref(),
                            launch.token,
                            10_000,
                        )
                        .await?;
                        let fill = execute_pons_v1_buy(&_ctx, &route, eth_wei, gas_gwei).await?;
                        Ok((route, fill))
                    },
                )
                .await;
            let (route, fill) = match result {
                Ok(Some(result)) => result,
                Ok(None) => return Ok(()),
                Err(error) => {
                    _ctx.store.increment_buy_fails(&today_utc()).await?;
                    return Err(error.into());
                }
            };
            persist_entry(
                &_ctx,
                &_signal,
                launch.token,
                Venue::PonsV1,
                route.pool.to_string(),
                serde_json::to_string(&route)?,
                exit,
                fill,
                None,
            )
            .await
        }
    }
}

struct EntryTiming {
    decoded_at: Instant,
    decode: &'static str,
    launcher_block: Option<u64>,
}

fn ms_since(start: Instant, end: Instant) -> u128 {
    end.saturating_duration_since(start).as_millis()
}

async fn fetch_tx_block_number(rpc: &str, tx_hash: B256) -> Option<u64> {
    let url = rpc.parse().ok()?;
    let provider = ProviderBuilder::new().on_http(url);
    provider
        .get_transaction_receipt(tx_hash)
        .await
        .ok()?
        .and_then(|receipt| receipt.block_number)
}

pub async fn handle_dump(burst: &DumpBurst, ctx: &TradeContext) -> Result<()> {
    handle_dump_with(burst, &ctx.runtime, &ctx.store).await
}

async fn handle_dump_with(burst: &DumpBurst, runtime: &RuntimeState, store: &Store) -> Result<()> {
    runtime.block_dump(burst.token);
    for position in store.list_open_positions().await? {
        if position.token == burst.token {
            store.request_dump_flat(position.id).await?;
        }
    }
    Ok(())
}

pub async fn handle_add(token: Address, tx_unix: u64, ctx: TradeContext) -> Result<()> {
    wait_until_add_second_elapsed(tx_unix).await;
    handle_add_with(token, &ctx.runtime, &ctx.store, || async {
        execute_add_buy(&ctx, token).await?;
        Ok(())
    })
    .await
}

async fn wait_until_add_second_elapsed(tx_unix: u64) {
    let cap = Duration::from_secs(1);
    let started = tokio::time::Instant::now();
    loop {
        if Utc::now().timestamp() > tx_unix as i64 {
            return;
        }
        if started.elapsed() >= cap {
            return;
        }
        let slice = cap
            .saturating_sub(started.elapsed())
            .min(Duration::from_millis(25));
        if slice.is_zero() {
            return;
        }
        sleep(slice).await;
    }
}

pub async fn handle_v2_watch(
    store: &Store,
    hopper: Address,
    tx_hash: alloy::primitives::B256,
) -> Result<()> {
    watched_not_bought(store, hopper, tx_hash).await
}

#[cfg(test)]
async fn handle_launch_with<B, BFut, H, HFut>(
    signal: LaunchSignal,
    runtime: &RuntimeState,
    store: &Store,
    pons_v1_launch_block: Option<u64>,
    mut buy: B,
    mut head_block: H,
) -> Result<()>
where
    B: FnMut() -> BFut,
    BFut: Future<Output = Result<()>>,
    H: FnMut() -> HFut,
    HFut: Future<Output = Result<u64>>,
{
    let snapshot = runtime.snapshot();
    if !snapshot.armed || snapshot.killed {
        return Ok(());
    }
    let Some(hopper_cfg) = snapshot.hoppers.get(&signal.hopper) else {
        return Ok(());
    };
    if !hopper_cfg.enabled {
        return Ok(());
    }
    if store.list_open_positions().await?.len() >= 3 {
        return Ok(());
    }
    if signal.venue == Venue::PonsV2 {
        watched_not_bought(store, signal.hopper, signal.tx.tx_hash).await?;
        return Ok(());
    }
    if signal.venue == Venue::PonsV1
        && pons_v1_launch_block
            .zip(Some(head_block().await?))
            .is_some_and(|(launch_block, head)| !pons_v1_buy_allowed(launch_block, head))
    {
        return Ok(());
    }
    buy().await
}

async fn handle_add_with<B, BFut>(
    token: Address,
    runtime: &RuntimeState,
    store: &Store,
    mut buy: B,
) -> Result<()>
where
    B: FnMut() -> BFut,
    BFut: Future<Output = Result<()>>,
{
    let snapshot = runtime.snapshot();
    if !snapshot.armed || snapshot.killed {
        return Ok(());
    }
    if snapshot.dump_blocked.contains(&token) {
        return Ok(());
    }
    let Some(position) = store
        .list_open_positions()
        .await?
        .into_iter()
        .find(|position| position.token == token)
    else {
        return Ok(());
    };
    if position.remaining_tokens <= 1e-12 || position.status != PositionStatus::Open {
        return Ok(());
    }
    if position.added || position.manual_flat_requested {
        return Ok(());
    }
    if runtime.snapshot().dump_blocked.contains(&token) {
        return Ok(());
    }
    buy().await
}

async fn persist_entry(
    ctx: &TradeContext,
    signal: &LaunchSignal,
    token: Address,
    venue: Venue,
    pool_id: String,
    pool_key_json: String,
    exit: crate::types::ExitProfile,
    fill: ExecFill,
    timing: Option<EntryTiming>,
) -> Result<()> {
    let opened_at = Utc::now();
    let day_utc = today_utc();
    let submit_at = fill
        .latency
        .as_ref()
        .map(|latency| latency.send_returned)
        .unwrap_or_else(Instant::now);
    let submit_ms = ms_since(signal.observed_at, submit_at);
    let decoded_ms = timing
        .as_ref()
        .map(|timing| ms_since(signal.observed_at, timing.decoded_at));
    let send_ms = fill
        .latency
        .as_ref()
        .map(|latency| ms_since(signal.observed_at, latency.send_started));
    let receipt_ms = fill
        .latency
        .as_ref()
        .map(|latency| ms_since(signal.observed_at, latency.receipt_at));
    let buy_block = fill.block_number;
    let launcher_block = timing.as_ref().and_then(|timing| timing.launcher_block);
    let entry_delta = match (buy_block, launcher_block) {
        (Some(buy), Some(launcher)) if buy >= launcher => Some(buy - launcher),
        _ => None,
    };
    let decode = timing.as_ref().map(|timing| timing.decode);
    let position_id = ctx
        .store
        .commit_buy_entry(
            &NewPosition {
                token,
                sender: signal.hopper,
                venue,
                pool_id,
                pool_key_json,
                detect_source: signal.detect_source,
                entry_tx: Some(fill.tx_hash.to_string()),
                entry_price: fill.price,
                original_tokens: fill.tokens,
                remaining_tokens: fill.tokens,
                peak_price: fill.price,
                last_mark_price: fill.price,
                exit: exit.clone(),
                legs_fired: vec![false; exit.tp_legs.len()],
                opened_at,
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
                added: false,
            },
            &NewFill {
                position_id: 0,
                side: FillSide::Buy,
                tokens: fill.tokens,
                eth: fill.eth,
                reason: None,
                tx_hash: Some(fill.tx_hash.to_string()),
                at: opened_at,
                day_utc,
                realized_pnl_eth_delta: 0.0,
            },
        )
        .await?;
    ctx.runtime.set_open_token(token);
    ctx.store
        .set_hopper_last_launch(
            signal.hopper,
            &format!("{} {}", venue.as_str(), opened_at.format("%H:%M:%S")),
        )
        .await?;
    ctx.store
        .append_event(
            match venue {
                Venue::Instant => "instant_buy",
                Venue::PonsV1 => "pons_v1_buy",
                Venue::PonsV2 => "pons_v2_watch",
            },
            &format!(
                "hopper={} token={} venue={} submit_ms={}{}{}{}{}{}{}{}",
                signal.hopper,
                token,
                venue.as_str(),
                submit_ms,
                decode
                    .map(|value| format!(" decode={value}"))
                    .unwrap_or_default(),
                decoded_ms
                    .map(|value| format!(" decoded_ms={value}"))
                    .unwrap_or_default(),
                send_ms
                    .map(|value| format!(" send_ms={value}"))
                    .unwrap_or_default(),
                receipt_ms
                    .map(|value| format!(" receipt_ms={value}"))
                    .unwrap_or_default(),
                entry_delta
                    .map(|value| format!(" entry_delta={value}"))
                    .unwrap_or_default(),
                launcher_block
                    .map(|value| format!(" launcher_block={value}"))
                    .unwrap_or_default(),
                buy_block
                    .map(|value| format!(" buy_block={value}"))
                    .unwrap_or_default(),
            ),
        )
        .await?;
    spawn_manager(position_id, ctx.clone()).await;
    if venue == Venue::Instant {
        spawn_new_ticker_lookup(ctx, signal.hopper, token);
    }
    Ok(())
}

fn spawn_new_ticker_lookup(ctx: &TradeContext, hopper: Address, token: Address) {
    let runtime = ctx.runtime.clone();
    let rpc = ctx.wallet.rpc_url().to_owned();
    tokio::spawn(async move {
        let symbol = fetch_erc20_symbol(&rpc, token).await;
        runtime.note_symbol(hopper, symbol);
    });
}

async fn fetch_erc20_symbol(rpc: &str, token: Address) -> Option<String> {
    let url = rpc.parse().ok()?;
    let provider = ProviderBuilder::new().on_http(url);
    timeout(
        Duration::from_secs(2),
        IERC20Symbol::new(token, provider).symbol().call(),
    )
    .await
    .ok()?
    .ok()
    .map(|out| out._0)
    .filter(|symbol| !symbol.trim().is_empty())
}

async fn execute_add_buy(ctx: &TradeContext, token: Address) -> Result<()> {
    let snapshot = ctx.runtime.snapshot();
    let add_weth = snapshot.defaults.add_weth;
    let gas_gwei = snapshot.defaults.gas_gwei;
    ensure!(add_weth > 0.0, "add_weth must be > 0");
    ensure!(gas_gwei > 0.0, "gas_gwei must be > 0");
    let eth_wei = eth_to_wei(add_weth)?;
    let position = ctx
        .store
        .list_open_positions()
        .await?
        .into_iter()
        .find(|position| position.token == token)
        .context("open position for add")?;
    let fill = match position.venue {
        Venue::Instant => {
            let pool_key: crate::detect::PoolKey =
                serde_json::from_str(&position.pool_key_json).context("parse V4 pool key")?;
            execute_buy_with_retry(|| async {
                let mut guard = ctx.pool.acquire().await;
                let wallet = Arc::clone(&guard.slot.wallet);
                let nonce = Arc::clone(&guard.slot.nonce);
                let reserved = guard.take_reserved_lock();
                crate::exec::v4::buy_exact_eth_reserved(
                    ctx.cfg.as_ref(),
                    wallet.as_ref(),
                    nonce.as_ref(),
                    &ctx.runtime,
                    &pool_key,
                    eth_wei,
                    0,
                    gas_gwei,
                    reserved,
                )
                .await
            })
            .await?
        }
        Venue::PonsV1 => {
            let route: V3Route =
                serde_json::from_str(&position.pool_key_json).context("parse V3 route")?;
            execute_pons_v1_buy(ctx, &route, eth_wei, gas_gwei).await?
        }
        Venue::PonsV2 => return Ok(()),
    };
    let opened_at = Utc::now();
    ctx.store
        .commit_add_fill(
            position.id,
            fill.tokens,
            &NewFill {
                position_id: position.id,
                side: FillSide::Buy,
                tokens: fill.tokens,
                eth: fill.eth,
                reason: Some("add".to_owned()),
                tx_hash: Some(fill.tx_hash.to_string()),
                at: opened_at,
                day_utc: today_utc(),
                realized_pnl_eth_delta: 0.0,
            },
        )
        .await?;
    ctx.runtime.mark_added(token);
    ctx.store
        .append_event(
            "add",
            &format!("token={token} tx={} eth={}", fill.tx_hash, fill.eth),
        )
        .await?;
    Ok(())
}

async fn execute_instant_buy(
    ctx: &TradeContext,
    launch: &crate::detect::InstantLaunch,
    eth_wei: u128,
    gas_gwei: f64,
) -> Result<ExecFill, ExecError> {
    execute_buy_with_retry(|| async {
        let mut guard = ctx.pool.acquire().await;
        let wallet = Arc::clone(&guard.slot.wallet);
        let nonce = Arc::clone(&guard.slot.nonce);
        let reserved = guard.take_reserved_lock();
        crate::exec::v4::buy_exact_eth_reserved(
            ctx.cfg.as_ref(),
            wallet.as_ref(),
            nonce.as_ref(),
            &ctx.runtime,
            &launch.pool_key,
            eth_wei,
            0,
            gas_gwei,
            reserved,
        )
        .await
    })
    .await
}

async fn execute_pons_v1_buy(
    ctx: &TradeContext,
    route: &V3Route,
    eth_wei: u128,
    gas_gwei: f64,
) -> Result<ExecFill, ExecError> {
    let selector = launch_block_buy_blocked_selector();
    let first = execute_buy_with_retry(|| async {
        let mut guard = ctx.pool.acquire().await;
        let wallet = Arc::clone(&guard.slot.wallet);
        let nonce = Arc::clone(&guard.slot.nonce);
        let reserved = guard.take_reserved_lock();
        crate::exec::v3::buy_exact_eth_reserved(
            ctx.cfg.as_ref(),
            wallet.as_ref(),
            nonce.as_ref(),
            &ctx.runtime,
            route,
            eth_wei,
            0,
            gas_gwei,
            reserved,
        )
        .await
    })
    .await;
    match first {
        Err(error) if error.matches_revert_selector(selector) => {
            let rpc = crate::wallet::cheap_rpc_url(ctx.cfg.as_ref())
                .map_err(|e| ExecError::pre_broadcast(e.to_string()))?;
            let provider = crate::wallet::cheap_http(rpc)
                .map_err(|e| ExecError::pre_broadcast(e.to_string()))?;
            let head = provider
                .get_block_number()
                .await
                .map_err(|e| ExecError::pre_broadcast(format!("head block: {e}")))?;
            wait_for_next_head(rpc, head)
                .await
                .map_err(|e| ExecError::pre_broadcast(e.to_string()))?;
            let mut guard = ctx.pool.acquire().await;
            let wallet = Arc::clone(&guard.slot.wallet);
            let nonce = Arc::clone(&guard.slot.nonce);
            let reserved = guard.take_reserved_lock();
            crate::exec::v3::buy_exact_eth_reserved(
                ctx.cfg.as_ref(),
                wallet.as_ref(),
                nonce.as_ref(),
                &ctx.runtime,
                route,
                eth_wei,
                0,
                gas_gwei,
                reserved,
            )
            .await
        }
        other => other,
    }
}

async fn execute_buy_with_retry<F, Fut>(mut buy: F) -> Result<ExecFill, ExecError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<ExecFill, ExecError>>,
{
    match buy().await {
        Ok(fill) => Ok(fill),
        Err(error) if error.is_retryable() => buy().await,
        Err(error) => Err(error),
    }
}

trait DedupAttemptError {
    fn should_complete_claim(&self) -> bool {
        false
    }
}

impl DedupAttemptError for ExecError {
    fn should_complete_claim(&self) -> bool {
        matches!(self, ExecError::PostBroadcast { .. }) || self.tx_hash().is_some()
    }
}

impl DedupAttemptError for anyhow::Error {}

async fn buy_with_attempt_dedup<T, E, F, Fut>(
    venue: Venue,
    token: Address,
    hopper: Address,
    attempt_dedup: &AttemptDedup,
    buy: F,
) -> Result<Option<T>, E>
where
    E: DedupAttemptError,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let should_dedup = matches!(venue, Venue::Instant | Venue::PonsV1);
    if should_dedup && !attempt_dedup.try_claim(token, hopper) {
        return Ok(None);
    }

    match buy().await {
        Ok(value) => {
            if should_dedup {
                attempt_dedup.complete(token, hopper);
            }
            Ok(Some(value))
        }
        Err(error) => {
            if should_dedup {
                if error.should_complete_claim() {
                    attempt_dedup.complete(token, hopper);
                } else {
                    attempt_dedup.abort(token, hopper);
                }
            }
            Err(error)
        }
    }
}

async fn resolve_pons_v1_launch(
    rpc: &str,
    tx: &crate::feed::FeedTx,
    factory: Address,
) -> Result<Option<PonsV1Launch>> {
    const ATTEMPTS: usize = 8;
    const DELAY_MS: u64 = 250;
    let provider = ProviderBuilder::new().on_http(rpc.parse().context("parse rpc url")?);
    for attempt in 0..ATTEMPTS {
        if let Some(receipt) = provider.get_transaction_receipt(tx.tx_hash).await? {
            for log in receipt.inner.logs() {
                if log.inner.address == factory {
                    if let Some(launch) = decode_pons_v1_token_launched(log) {
                        return Ok(Some(launch));
                    }
                }
            }
            return Ok(None);
        }
        if attempt + 1 < ATTEMPTS {
            sleep(Duration::from_millis(DELAY_MS)).await;
        }
    }
    Ok(None)
}

async fn wait_until_pons_v1_allowed(rpc: &str, launch_block: u64) -> Result<()> {
    let provider = ProviderBuilder::new().on_http(rpc.parse().context("parse rpc url")?);
    loop {
        let head = provider.get_block_number().await?;
        if pons_v1_buy_allowed(launch_block, head) {
            return Ok(());
        }
        sleep(Duration::from_millis(250)).await;
    }
}

async fn wait_for_next_head(rpc: &str, current_head: u64) -> Result<()> {
    let provider = crate::wallet::cheap_http(rpc)?;
    loop {
        let head = provider.get_block_number().await?;
        if head > current_head {
            return Ok(());
        }
        sleep(Duration::from_millis(250)).await;
    }
}

fn launch_block_buy_blocked_selector() -> [u8; 4] {
    let hash = keccak256("LaunchBlockBuyBlocked()".as_bytes());
    [hash[0], hash[1], hash[2], hash[3]]
}

async fn watched_not_bought(
    store: &Store,
    hopper: Address,
    tx_hash: alloy::primitives::B256,
) -> Result<()> {
    let now = Utc::now();
    store
        .set_hopper_last_launch(
            hopper,
            &format!("{} {}", Venue::PonsV2.as_str(), now.format("%H:%M:%S")),
        )
        .await?;
    store
        .append_event(
            "pons_v2_watch",
            &format!("hopper={hopper} tx={tx_hash} watched-not-bought"),
        )
        .await
}

fn eth_to_wei(eth: f64) -> Result<u128> {
    const WEI_PER_ETH: f64 = 1e18;
    ensure!(eth.is_finite(), "eth amount must be finite");
    ensure!(eth >= 0.0, "eth amount must be non-negative");
    Ok((eth * WEI_PER_ETH).round() as u128)
}

fn today_utc() -> String {
    Utc::now().date_naive().format("%F").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::{DumpTracker, SIZE_SHOOTERS};
    use crate::feed::FeedTx;
    use crate::store::{NewPosition, PositionStatus, StoredGlobals};
    use crate::types::{
        default_exit_profile, DetectSource, GlobalDefaults, HopperConfig, HopperSource, Venue,
    };
    use crate::watcher::{handle_feed_tx, WatchEvent, WatcherConfig};
    use alloy::primitives::{Address, Bytes, B256, U256};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    fn launch_signal(hopper: Address, venue: Venue) -> LaunchSignal {
        LaunchSignal {
            hopper,
            venue,
            tx: FeedTx {
                tx_hash: B256::from([7; 32]),
                from: hopper,
                to: Some(addr(9)),
                input: Bytes::from(vec![0u8; 4]),
                value: U256::ZERO,
                timestamp: Some(1_700_000_000),
            },
            detect_source: DetectSource::Feed,
            observed_at: Instant::now(),
        }
    }

    async fn armed_runtime(hopper: Address) -> (Store, RuntimeState) {
        let store = Store::open_temp().await.unwrap();
        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults::default(),
            })
            .await
            .unwrap();
        store
            .upsert_hopper(&HopperConfig {
                address: hopper,
                enabled: true,
                buy_weth: 0.0,
                gas_gwei: None,
                mode: crate::types::ExitMode::Scalp,
                exit: crate::types::exit_profile_for_mode(crate::types::ExitMode::Scalp).unwrap(),
                source: HopperSource::Manual,
                last_seen_unix: 1_700_000_000,
                last_launch: None,
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        (store, runtime)
    }

    #[tokio::test]
    async fn pons_v2_handle_does_not_call_buy() {
        let hopper = addr(1);
        let (store, runtime) = armed_runtime(hopper).await;
        let buys = Arc::new(AtomicU32::new(0));
        let buy_counter = Arc::clone(&buys);

        handle_launch_with(
            launch_signal(hopper, Venue::PonsV2),
            &runtime,
            &store,
            None,
            move || {
                let buy_counter = Arc::clone(&buy_counter);
                async move {
                    buy_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            || async { Ok(101) },
        )
        .await
        .unwrap();

        assert_eq!(buys.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn pons_v1_skips_equal_head_and_launch_block() {
        let hopper = addr(2);
        let (store, runtime) = armed_runtime(hopper).await;
        let buys = Arc::new(AtomicU32::new(0));
        let buy_counter = Arc::clone(&buys);

        handle_launch_with(
            launch_signal(hopper, Venue::PonsV1),
            &runtime,
            &store,
            Some(100),
            move || {
                let buy_counter = Arc::clone(&buy_counter);
                async move {
                    buy_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            || async { Ok(100) },
        )
        .await
        .unwrap();

        assert_eq!(buys.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn pons_v1_duplicate_signal_only_buys_once_per_token_and_hopper() {
        let hopper = addr(3);
        let token = addr(4);
        let dedup = AttemptDedup::new();
        let buys = Arc::new(AtomicU32::new(0));

        for _ in 0..2 {
            let buy_counter = Arc::clone(&buys);
            buy_with_attempt_dedup(Venue::PonsV1, token, hopper, &dedup, move || async move {
                buy_counter.fetch_add(1, Ordering::SeqCst);
                Ok::<(), anyhow::Error>(())
            })
            .await
            .unwrap();
        }

        assert_eq!(buys.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn post_broadcast_error_keeps_attempt_claimed() {
        let hopper = addr(5);
        let token = addr(6);
        let dedup = AttemptDedup::new();
        let buys = Arc::new(AtomicU32::new(0));

        for _ in 0..2 {
            let buy_counter = Arc::clone(&buys);
            let result =
                buy_with_attempt_dedup(Venue::Instant, token, hopper, &dedup, move || async move {
                    buy_counter.fetch_add(1, Ordering::SeqCst);
                    Err::<(), ExecError>(ExecError::post_broadcast(
                        "send may have landed",
                        Some(B256::from([9; 32])),
                    ))
                })
                .await;
            match result {
                Err(_) => {}
                Ok(None) => {}
                Ok(Some(())) => panic!("duplicate post-broadcast attempt should not buy"),
            }
        }

        assert_eq!(buys.load(Ordering::SeqCst), 1);
    }

    async fn insert_open(store: &Store, token: Address, remaining: f64) -> i64 {
        store
            .insert_position(&NewPosition {
                token,
                sender: addr(2),
                venue: Venue::Instant,
                pool_id: "pool".to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: DetectSource::Feed,
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 10.0,
                remaining_tokens: remaining,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: default_exit_profile(),
                legs_fired: vec![false, false],
                opened_at: Utc::now(),
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
                added: false,
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn handle_launch_refuses_when_disarmed() {
        let hopper = addr(8);
        let (store, runtime) = armed_runtime(hopper).await;
        runtime.set_armed(false);
        let buys = Arc::new(AtomicU32::new(0));
        let buy_counter = Arc::clone(&buys);
        handle_launch_with(
            launch_signal(hopper, Venue::Instant),
            &runtime,
            &store,
            None,
            move || {
                let buy_counter = Arc::clone(&buy_counter);
                async move {
                    buy_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            || async { Ok(101) },
        )
        .await
        .unwrap();
        assert_eq!(buys.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn handle_launch_caps_at_three_open_positions() {
        let hopper = addr(9);
        let (store, runtime) = armed_runtime(hopper).await;
        for i in 1..=3 {
            insert_open(&store, addr(10 + i), 10.0).await;
        }
        let buys = Arc::new(AtomicU32::new(0));
        let buy_counter = Arc::clone(&buys);
        handle_launch_with(
            launch_signal(hopper, Venue::Instant),
            &runtime,
            &store,
            None,
            move || {
                let buy_counter = Arc::clone(&buy_counter);
                async move {
                    buy_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            || async { Ok(101) },
        )
        .await
        .unwrap();
        assert_eq!(buys.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn add_rejected_when_disarmed() {
        let hopper = addr(11);
        let token = addr(12);
        let (store, runtime) = armed_runtime(hopper).await;
        insert_open(&store, token, 10.0).await;
        runtime.set_armed(false);
        let buys = Arc::new(AtomicU32::new(0));
        let buy_counter = Arc::clone(&buys);
        handle_add_with(token, &runtime, &store, move || {
            let buy_counter = Arc::clone(&buy_counter);
            async move {
                buy_counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap();
        assert_eq!(buys.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn add_rejected_when_already_flat() {
        let hopper = addr(13);
        let token = addr(14);
        let (store, runtime) = armed_runtime(hopper).await;
        insert_open(&store, token, 0.0).await;
        let buys = Arc::new(AtomicU32::new(0));
        let buy_counter = Arc::clone(&buys);
        handle_add_with(token, &runtime, &store, move || {
            let buy_counter = Arc::clone(&buy_counter);
            async move {
                buy_counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap();
        assert_eq!(buys.load(Ordering::SeqCst), 0);
    }

    fn encode_one_target(target: Address, amount: U256) -> Vec<u8> {
        let mut tail = vec![0u8; 32 * 6];
        tail[31] = 0x40;
        tail[63] = 0x80;
        tail[95] = 0x01;
        tail[108..128].copy_from_slice(target.as_slice());
        tail[159] = 0x01;
        amount
            .to_be_bytes::<32>()
            .iter()
            .enumerate()
            .for_each(|(i, b)| tail[160 + i] = *b);
        tail
    }

    fn size_tx(helper: Address, from: Address, target: Address, n: u8) -> FeedTx {
        let mut input = SIZE_SHOOTERS.to_vec();
        input.extend(encode_one_target(target, U256::from(1u8)));
        FeedTx {
            tx_hash: B256::from([n; 32]),
            from,
            to: Some(helper),
            input: Bytes::from(input),
            value: U256::ZERO,
            timestamp: Some(1_700_000_000),
        }
    }

    fn ur_tx(from: Address, ur: Address, n: u8) -> FeedTx {
        FeedTx {
            tx_hash: B256::from([n; 32]),
            from,
            to: Some(ur),
            input: Bytes::from(vec![0x35, 0x87, 0x91, 0xbd]),
            value: U256::ZERO,
            timestamp: Some(1_700_000_000),
        }
    }

    #[tokio::test]
    async fn failed_add_leaves_token_available_for_retry() {
        let hopper = addr(15);
        let token = addr(16);
        let shooter = addr(0xfa);
        let helper = addr(0xac);
        let operator = addr(0x62);
        let (store, runtime) = armed_runtime(hopper).await;
        insert_open(&store, token, 10.0).await;
        runtime.promote_pointer(crate::types::PointerRole::Operator, operator);
        runtime.promote_pointer(crate::types::PointerRole::Helper, helper);
        runtime.set_open_token(token);

        let cfg = WatcherConfig::default();
        let mut dump = DumpTracker::new(3);
        handle_feed_tx(
            &size_tx(helper, operator, shooter, 1),
            &runtime,
            &mut dump,
            &cfg,
            DetectSource::Feed,
        );
        let first = handle_feed_tx(
            &ur_tx(shooter, cfg.universal_router, 2),
            &runtime,
            &mut dump,
            &cfg,
            DetectSource::Feed,
        );
        assert!(first.iter().any(|e| matches!(
            e,
            WatchEvent::Add { shooter: s, token: t, .. } if *s == shooter && *t == token
        )));

        let err = handle_add_with(token, &runtime, &store, || async {
            anyhow::bail!("add buy failed")
        })
        .await;
        assert!(err.is_err());
        assert!(
            !runtime.snapshot().added_tokens.contains(&token),
            "add must stay available until a fill commits"
        );

        let second = handle_feed_tx(
            &ur_tx(shooter, cfg.universal_router, 3),
            &runtime,
            &mut dump,
            &cfg,
            DetectSource::Feed,
        );
        let buys = Arc::new(AtomicU32::new(0));
        let buy_counter = Arc::clone(&buys);
        handle_add_with(token, &runtime, &store, move || {
            let buy_counter = Arc::clone(&buy_counter);
            async move {
                buy_counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap();
        assert!(second.iter().any(|e| matches!(
            e,
            WatchEvent::Add { shooter: s, token: t, .. } if *s == shooter && *t == token
        )));
        assert_eq!(buys.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dump_cluster_same_second_zero_add_buys() {
        let hopper = addr(17);
        let token = addr(18);
        let helper = addr(0xac);
        let operator = addr(0x62);
        let (store, runtime) = armed_runtime(hopper).await;
        insert_open(&store, token, 10.0).await;
        runtime.promote_pointer(crate::types::PointerRole::Operator, operator);
        runtime.promote_pointer(crate::types::PointerRole::Helper, helper);
        runtime.set_open_token(token);

        let cfg = WatcherConfig::default();
        let mut dump = DumpTracker::new(3);
        let mut all = Vec::new();
        for i in 1..=3u8 {
            let shooter = Address::from([i; 20]);
            handle_feed_tx(
                &size_tx(helper, operator, shooter, i),
                &runtime,
                &mut dump,
                &cfg,
                DetectSource::Feed,
            );
            all.extend(handle_feed_tx(
                &ur_tx(shooter, cfg.universal_router, i + 10),
                &runtime,
                &mut dump,
                &cfg,
                DetectSource::Feed,
            ));
        }
        assert!(all.iter().any(|e| matches!(e, WatchEvent::Dump(_))));

        let buys = Arc::new(AtomicU32::new(0));
        for event in &all {
            match event {
                WatchEvent::Add {
                    token: t,
                    timestamp,
                    ..
                } => {
                    wait_until_add_second_elapsed(*timestamp).await;
                    let buy_counter = Arc::clone(&buys);
                    handle_add_with(*t, &runtime, &store, move || {
                        let buy_counter = Arc::clone(&buy_counter);
                        async move {
                            buy_counter.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }
                    })
                    .await
                    .unwrap();
                }
                WatchEvent::Dump(burst) => {
                    handle_dump_with(burst, &runtime, &store).await.unwrap();
                }
                _ => {}
            }
        }
        assert_eq!(buys.load(Ordering::SeqCst), 0);
    }
}
