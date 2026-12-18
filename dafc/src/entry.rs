use crate::config::Config;
use crate::detect::{
    decode_pons_v1_token_launched, pons_v1_buy_allowed, resolve_instant_launch, AttemptDedup,
    FadeBurst, PonsV1Launch,
};
use crate::exec::{ExecError, ExecFill, ExecSendLock, V3Route, WalletPool};
use crate::nonce::NonceManager;
use crate::position::spawn_manager;
use crate::runtime::RuntimeState;
use crate::store::{FillSide, NewFill, NewPosition, PositionStatus, Store};
use crate::types::Venue;
use crate::wallet::HotWallet;
use crate::watcher::LaunchSignal;
use alloy::primitives::{keccak256, Address};
use alloy::providers::{Provider, ProviderBuilder};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use std::future::Future;
use std::sync::Arc;
use tokio::time::{sleep, Duration};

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
    let Some(hopper_cfg) = snapshot.hoppers.get(&_signal.hopper).cloned() else {
        return Ok(());
    };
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
            let rpc = rpc_url(&_ctx)?;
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
                    persist_entry(
                        &_ctx,
                        &_signal,
                        launch.token,
                        Venue::Instant,
                        launch.pool_id.to_string(),
                        serde_json::to_string(&launch.pool_key)?,
                        exit,
                        fill,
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
            let rpc = rpc_url(&_ctx)?;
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
            )
            .await
        }
    }
}

pub async fn handle_fade(burst: &FadeBurst, ctx: &TradeContext) -> Result<()> {
    for position in ctx.store.list_open_positions().await? {
        if burst.sweepers.contains(&position.sender) {
            ctx.store.request_fade_flat(position.id).await?;
        }
    }
    Ok(())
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

async fn persist_entry(
    ctx: &TradeContext,
    signal: &LaunchSignal,
    token: Address,
    venue: Venue,
    pool_id: String,
    pool_key_json: String,
    exit: crate::types::ExitProfile,
    fill: ExecFill,
) -> Result<()> {
    let opened_at = Utc::now();
    let day_utc = today_utc();
    let submit_ms = signal
        .tx
        .timestamp
        .map(|ts| ((opened_at.timestamp_millis() - (ts as i64 * 1000)).max(0)) as f64);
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
                "hopper={} token={} venue={} submit_ms={}",
                signal.hopper,
                token,
                venue.as_str(),
                submit_ms.unwrap_or(0.0).round() as i64
            ),
        )
        .await?;
    spawn_manager(position_id, ctx.clone()).await;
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
            let rpc = rpc_url(ctx).map_err(|e| ExecError::pre_broadcast(e.to_string()))?;
            let provider = ProviderBuilder::new().on_http(
                rpc.parse()
                    .map_err(|e| ExecError::pre_broadcast(format!("rpc url: {e}")))?,
            );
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
    let provider = ProviderBuilder::new().on_http(rpc.parse().context("parse rpc url")?);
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
        .set_hopper_last_launch(hopper, &format!("{} {}", Venue::PonsV2.as_str(), now.format("%H:%M:%S")))
        .await?;
    store
        .append_event(
            "pons_v2_watch",
            &format!("hopper={hopper} tx={tx_hash} watched-not-bought"),
        )
        .await
}

fn rpc_url(ctx: &TradeContext) -> Result<&str> {
    if !ctx.cfg.alchemy_rpc.trim().is_empty() {
        Ok(ctx.cfg.alchemy_rpc.as_str())
    } else if !ctx.cfg.public_rpc.trim().is_empty() {
        Ok(ctx.cfg.public_rpc.as_str())
    } else {
        let rpc = ctx.wallet.rpc_url();
        ensure!(!rpc.trim().is_empty(), "no RPC configured");
        Ok(rpc)
    }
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
    use crate::feed::FeedTx;
    use crate::store::StoredGlobals;
    use crate::types::{DetectSource, GlobalDefaults, HopperConfig, HopperSource, Venue};
    use alloy::primitives::{Address, Bytes, B256, U256};
    use std::sync::atomic::{AtomicU32, Ordering};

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
                chain: "rh".to_owned(),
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
            let result = buy_with_attempt_dedup(
                Venue::Instant,
                token,
                hopper,
                &dedup,
                move || async move {
                    buy_counter.fetch_add(1, Ordering::SeqCst);
                    Err::<(), ExecError>(ExecError::post_broadcast(
                        "send may have landed",
                        Some(B256::from([9; 32])),
                    ))
                },
            )
            .await;
            match result {
                Err(_) => {}
                Ok(None) => {}
                Ok(Some(())) => panic!("duplicate post-broadcast attempt should not buy"),
            }
        }

        assert_eq!(buys.load(Ordering::SeqCst), 1);
    }
}
