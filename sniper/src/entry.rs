use crate::config::Config;
use crate::detect::PoolKey;
use crate::exec::{buy_exact_eth, ExecError, ExecFill};
use crate::position::spawn_manager;
use crate::runtime::RuntimeState;
use crate::store::{FillSide, NewFill, NewPosition, PositionStatus, Store};
use crate::wallet::WalletPool;
use crate::watcher::LaunchEvent;
use alloy::primitives::{Address, U256};
use anyhow::{ensure, Result};
use chrono::Utc;
use std::future::Future;
use std::sync::Arc;

const WEI_PER_ETH: f64 = 1e18;

#[derive(Clone)]
pub struct TradeContext {
    pub cfg: Arc<Config>,
    pub runtime: RuntimeState,
    pub store: Store,
    pub pool: Arc<WalletPool>,
}

impl TradeContext {
    pub fn new(
        cfg: Arc<Config>,
        runtime: RuntimeState,
        store: Store,
        pool: Arc<WalletPool>,
    ) -> Self {
        Self {
            cfg,
            runtime,
            store,
            pool,
        }
    }
}

#[derive(Debug, Clone)]
struct BuyRequest {
    pool_key: PoolKey,
    eth_wei: u128,
    gas_gwei: f64,
}

pub async fn handle_launch(evt: LaunchEvent, ctx: TradeContext) -> Result<()> {
    let snapshot = ctx.runtime.snapshot();
    if !snapshot.armed || snapshot.killed {
        return Ok(());
    }
    let Some(sender_cfg) = snapshot.senders.get(&evt.launch.sender) else {
        return Ok(());
    };
    if !sender_cfg.enabled {
        return Ok(());
    }
    let buy_eth = if sender_cfg.buy_weth > 0.0 {
        sender_cfg.buy_weth
    } else {
        snapshot.defaults.buy_weth
    };
    let need = U256::from(eth_to_wei(buy_eth)?);
    ctx.pool.refresh_balances().await;
    let Some(slot) = ctx.pool.pick_ready(need) else {
        tracing::warn!(sender = %evt.launch.sender, token = %evt.launch.token, "no-wallet-ready");
        ctx.store.append_event("skip", "no-wallet-ready").await?;
        return Ok(());
    };
    let buy_ctx = ctx.clone();
    let spawn_ctx = ctx.clone();
    let buy_slot = Arc::clone(&slot);
    let spawn_slot = Arc::clone(&slot);

    handle_launch_with(
        evt,
        &ctx.runtime,
        &ctx.store,
        slot.wallet.address,
        move |request| {
            let buy_ctx = buy_ctx.clone();
            let slot = Arc::clone(&buy_slot);
            async move {
                buy_exact_eth(
                    buy_ctx.cfg.as_ref(),
                    slot.swapper,
                    &slot.wallet,
                    slot.nonce.as_ref(),
                    &slot.send_lock,
                    &buy_ctx.runtime,
                    &request.pool_key,
                    request.eth_wei,
                    0,
                    request.gas_gwei,
                )
                .await
            }
        },
        move |position_id| {
            let spawn_ctx = spawn_ctx.clone();
            let slot = Arc::clone(&spawn_slot);
            async move {
                spawn_manager(position_id, spawn_ctx, slot).await;
            }
        },
    )
    .await
}

async fn handle_launch_with<B, BFut, S, SFut>(
    evt: LaunchEvent,
    runtime: &RuntimeState,
    store: &Store,
    wallet_address: Address,
    mut buy: B,
    mut spawn: S,
) -> Result<()>
where
    B: FnMut(BuyRequest) -> BFut,
    BFut: Future<Output = Result<ExecFill, ExecError>>,
    S: FnMut(i64) -> SFut,
    SFut: Future<Output = ()>,
{
    let snapshot = runtime.snapshot();
    if !snapshot.armed || snapshot.killed {
        return Ok(());
    }

    let Some(sender_cfg) = snapshot.senders.get(&evt.launch.sender) else {
        return Ok(());
    };
    if !sender_cfg.enabled {
        return Ok(());
    }

    let buy_weth = if sender_cfg.buy_weth > 0.0 {
        sender_cfg.buy_weth
    } else {
        snapshot.defaults.buy_weth
    };
    let gas_gwei = sender_cfg.gas_gwei.unwrap_or(snapshot.defaults.gas_gwei);
    let exit = sender_cfg.exit.clone();
    exit.validate()?;
    ensure!(buy_weth > 0.0, "buy_weth must be > 0");
    ensure!(gas_gwei > 0.0, "gas_gwei must be > 0");

    let buy_fill = match execute_buy_once_with_retry(
        BuyRequest {
            pool_key: evt.launch.pool_key.clone(),
            eth_wei: eth_to_wei(buy_weth)?,
            gas_gwei,
        },
        &mut buy,
    )
    .await
    {
        Ok(fill) => fill,
        Err(error) => {
            store.increment_buy_fails(&today_utc()).await?;
            if let Err(persist) = store
                .append_event(
                    "buy_fail",
                    &format!("buy fail {} {error}", evt.launch.token),
                )
                .await
            {
                tracing::warn!(?persist, "failed to persist buy_fail event");
            }
            return Err(error.into());
        }
    };

    let opened_at = Utc::now();
    let day_utc = today_utc();
    let position_id = match store
        .commit_buy_entry(
            &NewPosition {
                token: evt.launch.token,
                sender: evt.launch.sender,
                pool_id: evt.launch.pool_id.to_string(),
                pool_key_json: serde_json::to_string(&evt.launch.pool_key)?,
                detect_source: evt.detect_source,
                entry_tx: Some(buy_fill.tx_hash.to_string()),
                entry_price: buy_fill.price,
                original_tokens: buy_fill.tokens,
                remaining_tokens: buy_fill.tokens,
                peak_price: buy_fill.price,
                last_mark_price: buy_fill.price,
                exit,
                legs_fired: vec![false; sender_cfg.exit.tp_legs.len()],
                opened_at,
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
            },
            &NewFill {
                position_id: 0,
                side: FillSide::Buy,
                tokens: buy_fill.tokens,
                eth: buy_fill.eth,
                reason: None,
                tx_hash: Some(buy_fill.tx_hash.to_string()),
                at: opened_at,
                day_utc,
                realized_pnl_eth_delta: 0.0,
            },
            wallet_address,
        )
        .await
    {
        Ok(position_id) => position_id,
        Err(error) => {
            tracing::error!(
                ?error,
                tx_hash = %buy_fill.tx_hash,
                token = %evt.launch.token,
                sender = %evt.launch.sender,
                "CRITICAL: on-chain buy succeeded but entry persistence failed"
            );
            return Err(error);
        }
    };

    spawn(position_id).await;
    Ok(())
}

async fn execute_buy_once_with_retry<B, BFut>(
    request: BuyRequest,
    buy: &mut B,
) -> Result<ExecFill, ExecError>
where
    B: FnMut(BuyRequest) -> BFut,
    BFut: Future<Output = Result<ExecFill, ExecError>>,
{
    match buy(request.clone()).await {
        Ok(fill) => Ok(fill),
        Err(error) if error.is_retryable() => buy(request).await,
        Err(error) => Err(error),
    }
}

fn eth_to_wei(eth: f64) -> Result<u128> {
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
    use crate::detect::{InstantLaunch, PoolKey};
    use crate::exec::ExecFill;
    use crate::runtime::RuntimeState;
    use crate::store::{Store, StoredGlobals};
    use crate::types::{default_exit_profile, DetectSource, GlobalDefaults, SenderConfig};
    use crate::watcher::LaunchEvent;
    use alloy::primitives::{Address, B256};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use std::time::Instant;
    use tempfile::NamedTempFile;

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    fn launch_event(sender: Address, token: Address) -> LaunchEvent {
        LaunchEvent {
            launch: InstantLaunch {
                token,
                pool_key: PoolKey {
                    currency0: Address::ZERO,
                    currency1: token,
                    fee: 0,
                    tick_spacing: 60,
                    hooks: addr(9),
                },
                pool_id: B256::from([7; 32]),
                launcher_tx: B256::from([8; 32]),
                sender,
            },
            detect_source: DetectSource::Feed,
            detected_at: Instant::now(),
        }
    }

    async fn armed_runtime(
        sender: Address,
        sender_buy_weth: f64,
        default_buy_weth: f64,
    ) -> (NamedTempFile, Store, RuntimeState) {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults {
                    buy_weth: default_buy_weth,
                    ..GlobalDefaults::default()
                },
            })
            .await
            .unwrap();
        store
            .upsert_sender(&SenderConfig {
                address: sender,
                enabled: true,
                buy_weth: sender_buy_weth,
                gas_gwei: Some(0.5),
                mode: crate::types::ExitMode::Custom,
                exit: default_exit_profile(),
                source: crate::types::SenderSource::Manual,
                drip_from: None,
                drip_eth: None,
                last_event: None,
                armed_at: None,
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        (db, store, runtime)
    }

    async fn disarmed_runtime(sender: Address) -> (NamedTempFile, Store, RuntimeState) {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store
            .save_globals(&StoredGlobals {
                armed: false,
                killed: false,
                defaults: GlobalDefaults::default(),
            })
            .await
            .unwrap();
        store
            .upsert_sender(&SenderConfig {
                address: sender,
                enabled: true,
                buy_weth: 0.25,
                gas_gwei: Some(0.5),
                mode: crate::types::ExitMode::Custom,
                exit: default_exit_profile(),
                source: crate::types::SenderSource::Manual,
                drip_from: None,
                drip_eth: None,
                last_event: None,
                armed_at: None,
            })
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        (db, store, runtime)
    }

    #[tokio::test]
    async fn handle_launch_refuses_when_disarmed() {
        let sender = addr(1);
        let token = addr(2);
        let (_db, store, runtime) = disarmed_runtime(sender).await;
        let buy_called = Arc::new(AtomicBool::new(false));
        let spawn_called = Arc::new(AtomicBool::new(false));

        let buy_flag = Arc::clone(&buy_called);
        let spawn_flag = Arc::clone(&spawn_called);

        handle_launch_with(
            launch_event(sender, token),
            &runtime,
            &store,
            addr(0),
            move |_request| {
                let buy_flag = Arc::clone(&buy_flag);
                async move {
                    buy_flag.store(true, Ordering::SeqCst);
                    unreachable!("buy path should not be invoked when disarmed")
                }
            },
            move |_position_id| {
                let spawn_flag = Arc::clone(&spawn_flag);
                async move {
                    spawn_flag.store(true, Ordering::SeqCst);
                }
            },
        )
        .await
        .unwrap();

        assert!(!buy_called.load(Ordering::SeqCst));
        assert!(!spawn_called.load(Ordering::SeqCst));
        assert!(store.list_open_positions().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn handle_launch_uses_global_buy_weth_when_sender_size_zero() {
        let sender = addr(1);
        let token = addr(2);
        let default_buy_weth = 0.15;
        let (_db, store, runtime) = armed_runtime(sender, 0.0, default_buy_weth).await;
        let captured_eth_wei = Arc::new(std::sync::Mutex::new(None));
        let spawn_called = Arc::new(AtomicBool::new(false));

        let eth_flag = Arc::clone(&captured_eth_wei);
        let spawn_flag = Arc::clone(&spawn_called);

        handle_launch_with(
            launch_event(sender, token),
            &runtime,
            &store,
            addr(0),
            move |request| {
                let eth_flag = Arc::clone(&eth_flag);
                async move {
                    *eth_flag.lock().unwrap() = Some(request.eth_wei);
                    Ok(ExecFill {
                        tokens: 100.0,
                        eth: default_buy_weth,
                        tx_hash: B256::from([1; 32]),
                        price: default_buy_weth / 100.0,
                        attempt: None,
                    })
                }
            },
            move |_position_id| {
                let spawn_flag = Arc::clone(&spawn_flag);
                async move {
                    spawn_flag.store(true, Ordering::SeqCst);
                }
            },
        )
        .await
        .unwrap();

        let eth_wei = captured_eth_wei.lock().unwrap().expect("buy should run");
        assert_eq!(eth_wei, eth_to_wei(default_buy_weth).unwrap());
        assert!(spawn_called.load(Ordering::SeqCst));
        let positions = store.list_open_positions().await.unwrap();
        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0].wallet_address, Some(addr(0)));
    }

    #[tokio::test]
    async fn handle_launch_uses_sender_buy_weth_override() {
        let sender = addr(1);
        let token = addr(2);
        let sender_buy_weth = 0.25;
        let (_db, store, runtime) = armed_runtime(sender, sender_buy_weth, 0.15).await;
        let captured_eth_wei = Arc::new(std::sync::Mutex::new(None));

        let eth_flag = Arc::clone(&captured_eth_wei);

        handle_launch_with(
            launch_event(sender, token),
            &runtime,
            &store,
            addr(0),
            move |request| {
                let eth_flag = Arc::clone(&eth_flag);
                async move {
                    *eth_flag.lock().unwrap() = Some(request.eth_wei);
                    Ok(ExecFill {
                        tokens: 100.0,
                        eth: sender_buy_weth,
                        tx_hash: B256::from([2; 32]),
                        price: sender_buy_weth / 100.0,
                        attempt: None,
                    })
                }
            },
            |_position_id| async {},
        )
        .await
        .unwrap();

        let eth_wei = captured_eth_wei.lock().unwrap().expect("buy should run");
        assert_eq!(eth_wei, eth_to_wei(sender_buy_weth).unwrap());
    }

    #[tokio::test]
    async fn handle_launch_persists_buy_fail_reason() {
        let sender = addr(1);
        let token = addr(2);
        let (_db, store, runtime) = armed_runtime(sender, 0.05, 0.05).await;

        let err = handle_launch_with(
            launch_event(sender, token),
            &runtime,
            &store,
            addr(0),
            |_request| async { Err(ExecError::pre_broadcast("slippage")) },
            |_id| async {},
        )
        .await;

        assert!(err.is_err());
        let events = store.list_events(10).await.unwrap();
        assert!(
            events.iter().any(|( _at, kind, message)| {
                kind == "buy_fail"
                    && message.contains("slippage")
                    && message.contains(&token.to_string())
            }),
            "expected buy_fail event, got {events:?}"
        );
    }
}
