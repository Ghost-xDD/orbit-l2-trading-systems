use crate::config::Config;
use crate::exec::{buy_exact_eth, resolve_pool, ExecError, ExecFill, V3Route};
use crate::position::spawn_manager;
use crate::rebalance::RebalanceGate;
use crate::runtime::RuntimeState;
use crate::store::{FillSide, NewFill, NewPosition, PositionStatus, Store};
use crate::types::{GlobalDefaults, SenderConfig};
use crate::wallet::WalletPool;
use crate::watcher::CopyEvent;
use alloy::primitives::{Address, U256};
use anyhow::{ensure, Result};
use chrono::Utc;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

const WEI_PER_ETH: f64 = 1e18;

#[derive(Clone)]
pub struct TradeContext {
    pub cfg: Arc<Config>,
    pub runtime: RuntimeState,
    pub store: Store,
    pub pool: Arc<WalletPool>,
    pub rebalance_gate: RebalanceGate,
}

impl TradeContext {
    pub fn new(
        cfg: Arc<Config>,
        runtime: RuntimeState,
        store: Store,
        pool: Arc<WalletPool>,
        rebalance_gate: RebalanceGate,
    ) -> Self {
        Self {
            cfg,
            runtime,
            store,
            pool,
            rebalance_gate,
        }
    }

    pub fn spawn_rebalance(&self) {
        crate::rebalance::spawn_try_rebalance_live(crate::rebalance::rebalance_ctx(
            Arc::clone(&self.pool),
            self.store.clone(),
            self.runtime.clone(),
            Arc::clone(&self.cfg),
            Arc::clone(&self.rebalance_gate),
        ));
    }
}

#[derive(Debug, Clone)]
struct BuyRequest {
    route: V3Route,
    eth_wei: u128,
    gas_gwei: f64,
}

fn copy_buy_weth(sender: &SenderConfig, defaults: &GlobalDefaults) -> f64 {
    if sender.buy_weth > 0.0 {
        sender.buy_weth
    } else {
        defaults.buy_weth
    }
}

pub async fn handle_copy(evt: CopyEvent, ctx: TradeContext) -> Result<()> {
    let snapshot = ctx.runtime.snapshot();
    if !snapshot.armed || snapshot.killed {
        return Ok(());
    }
    let Some(sender_cfg) = snapshot.senders.get(&evt.signal.leader) else {
        return Ok(());
    };
    if !sender_cfg.enabled {
        return Ok(());
    }
    if !snapshot.copy_rail_on(sender_cfg.source) {
        tracing::info!(
            leader = %evt.signal.leader,
            source = sender_cfg.source.as_str(),
            "copy-rail-off"
        );
        ctx.store
            .append_event(
                "skip",
                &format!("copy-rail-off {}", sender_cfg.source.as_str()),
            )
            .await?;
        return Ok(());
    }
    let buy_eth = copy_buy_weth(sender_cfg, &snapshot.defaults);

    let opens = ctx.store.list_open_positions().await?;
    let mut open_by_wallet = HashMap::new();
    for position in opens {
        if let Some(wallet) = position.wallet_address {
            *open_by_wallet.entry(wallet).or_insert(0) += 1;
        }
    }
    let need = U256::from(eth_to_wei(buy_eth)?) + U256::from(crate::wallet::GAS_FLOOR_WEI);
    let Some(picked) = ctx.pool.pick_ready(need, &open_by_wallet) else {
        tracing::warn!(leader = %evt.signal.leader, token = %evt.signal.token, "no-wallet-ready");
        ctx.store.append_event("skip", "no-wallet-ready").await?;
        return Ok(());
    };
    let slot = picked.slot;
    let _pending_open = picked.pending_open;
    let route = resolve_pool(
        ctx.cfg.as_ref(),
        &slot.wallet,
        evt.signal.token,
        evt.signal.fee,
    )
    .await?;
    let buy_ctx = ctx.clone();
    let spawn_ctx = ctx.clone();
    let refresh_pool = Arc::clone(&ctx.pool);
    let buy_slot = Arc::clone(&slot);
    let spawn_slot = Arc::clone(&slot);
    let refresh_wallet = slot.wallet.address;
    let mut held = picked.send_guard;

    handle_copy_with(
        evt,
        route,
        &ctx.runtime,
        &ctx.store,
        slot.wallet.address,
        move |request| {
            let buy_ctx = buy_ctx.clone();
            let slot = Arc::clone(&buy_slot);
            let guard = held.take();
            async move {
                buy_exact_eth(
                    buy_ctx.cfg.as_ref(),
                    &slot.wallet,
                    slot.nonce.as_ref(),
                    &slot.send_lock,
                    &buy_ctx.runtime,
                    &request.route,
                    request.eth_wei,
                    0,
                    request.gas_gwei,
                    guard,
                )
                .await
            }
        },
        move |position_id| {
            let spawn_ctx = spawn_ctx.clone();
            let slot = Arc::clone(&spawn_slot);
            let pool = Arc::clone(&refresh_pool);
            let wallet = refresh_wallet;
            async move {
                tokio::spawn(async move {
                    pool.refresh_slot(wallet).await;
                });
                spawn_manager(position_id, spawn_ctx, slot).await;
            }
        },
    )
    .await?;
    ctx.spawn_rebalance();
    Ok(())
}

async fn handle_copy_with<B, BFut, S, SFut>(
    evt: CopyEvent,
    route: V3Route,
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

    let Some(sender_cfg) = snapshot.senders.get(&evt.signal.leader) else {
        return Ok(());
    };
    if !sender_cfg.enabled {
        return Ok(());
    }
    if !snapshot.copy_rail_on(sender_cfg.source) {
        tracing::info!(
            leader = %evt.signal.leader,
            source = sender_cfg.source.as_str(),
            "copy-rail-off"
        );
        store
            .append_event(
                "skip",
                &format!("copy-rail-off {}", sender_cfg.source.as_str()),
            )
            .await?;
        return Ok(());
    }

    let buy_weth = copy_buy_weth(sender_cfg, &snapshot.defaults);
    let gas_gwei = sender_cfg.gas_gwei.unwrap_or(snapshot.defaults.gas_gwei);
    let exit = sender_cfg.exit.clone();
    exit.validate()?;
    ensure!(buy_weth > 0.0, "buy_weth must be > 0");
    ensure!(gas_gwei > 0.0, "gas_gwei must be > 0");

    let buy_fill = match execute_buy_once_with_retry(
        BuyRequest {
            route: route.clone(),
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
                    &format!("buy fail {} {error}", evt.signal.token),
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
                token: evt.signal.token,
                sender: evt.signal.leader,
                pool_id: route.pool.to_string(),
                pool_key_json: serde_json::to_string(&route)?,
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
                token = %evt.signal.token,
                sender = %evt.signal.leader,
                "CRITICAL: on-chain buy succeeded but entry persistence failed"
            );
            return Err(error);
        }
    };

    let _ = store
        .append_event(
            "copy",
            &format!(
                "copied {} {buy_weth} ETH {}",
                evt.signal.token,
                evt.detect_source.as_str()
            ),
        )
        .await;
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
    use crate::detect::CopySignal;
    use crate::exec::{ExecFill, V3Route};
    use crate::runtime::RuntimeState;
    use crate::store::{Store, StoredGlobals};
    use crate::types::{
        default_exit_profile, DetectSource, GlobalDefaults, LeaderSource, SenderConfig,
    };
    use crate::watcher::CopyEvent;
    use alloy::primitives::{Address, B256, U256};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use std::time::Instant;
    use tempfile::NamedTempFile;

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    fn copy_event(leader: Address, token: Address) -> CopyEvent {
        CopyEvent {
            signal: CopySignal {
                leader,
                token,
                fee: 10_000,
                amount_in: U256::from(3_700_000_000_000_000_000u128),
                tx_hash: B256::from([8; 32]),
            },
            detect_source: DetectSource::Feed,
            detected_at: Instant::now(),
        }
    }

    fn route(token: Address) -> V3Route {
        V3Route {
            token,
            fee: 10_000,
            pool: addr(3),
            weth_is_token0: true,
        }
    }

    fn leader(address: Address, buy_weth: f64) -> SenderConfig {
        SenderConfig {
            address,
            enabled: true,
            buy_weth,
            gas_gwei: Some(0.5),
            mode: crate::types::ExitMode::Hybrid,
            exit: default_exit_profile(),
            source: LeaderSource::Manual,
            drip_from: None,
            drip_eth: None,
            last_event: None,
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
            .upsert_sender(&leader(sender, sender_buy_weth))
            .await
            .unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        (db, store, runtime)
    }

    #[tokio::test]
    async fn handle_copy_refuses_when_disarmed() {
        let sender = addr(1);
        let token = addr(2);
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        store
            .save_globals(&StoredGlobals {
                armed: false,
                killed: false,
                defaults: GlobalDefaults::default(),
            })
            .await
            .unwrap();
        store.upsert_sender(&leader(sender, 0.25)).await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let buy_called = Arc::new(AtomicBool::new(false));
        let buy_flag = Arc::clone(&buy_called);

        handle_copy_with(
            copy_event(sender, token),
            route(token),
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
            |_position_id| async {},
        )
        .await
        .unwrap();

        assert!(!buy_called.load(Ordering::SeqCst));
        assert!(store.list_open_positions().await.unwrap().is_empty());
    }

    async fn armed_runtime_with_source(
        sender: Address,
        source: LeaderSource,
    ) -> (NamedTempFile, Store, RuntimeState) {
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
        let mut row = leader(sender, 0.25);
        row.source = source;
        store.upsert_sender(&row).await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        (db, store, runtime)
    }

    async fn assert_copy_skipped(store: &Store, runtime: &RuntimeState, sender: Address) {
        let token = addr(2);
        let buy_called = Arc::new(AtomicBool::new(false));
        let buy_flag = Arc::clone(&buy_called);
        handle_copy_with(
            copy_event(sender, token),
            route(token),
            runtime,
            store,
            addr(0),
            move |_request| {
                let buy_flag = Arc::clone(&buy_flag);
                async move {
                    buy_flag.store(true, Ordering::SeqCst);
                    unreachable!("buy path should not be invoked when copy rail is off")
                }
            },
            |_position_id| async {},
        )
        .await
        .unwrap();
        assert!(!buy_called.load(Ordering::SeqCst));
        assert!(store.list_open_positions().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn handle_copy_skips_leftover_when_leftover_rail_off() {
        let sender = addr(1);
        let (_db, store, runtime) = armed_runtime_with_source(sender, LeaderSource::Manual).await;
        store.set_copy_leftover(false).await.unwrap();
        runtime.reload_from_store(&store).await.unwrap();
        assert_copy_skipped(&store, &runtime, sender).await;
    }

    #[tokio::test]
    async fn handle_copy_skips_callback_when_callback_rail_off() {
        let sender = addr(1);
        let (_db, store, runtime) = armed_runtime_with_source(sender, LeaderSource::Callback).await;
        store.set_copy_callback(false).await.unwrap();
        runtime.reload_from_store(&store).await.unwrap();
        assert_copy_skipped(&store, &runtime, sender).await;
    }

    #[tokio::test]
    async fn handle_copy_still_buys_leftover_when_callback_rail_off() {
        let sender = addr(1);
        let token = addr(2);
        let (_db, store, runtime) = armed_runtime_with_source(sender, LeaderSource::Drip).await;
        store.set_copy_callback(false).await.unwrap();
        runtime.reload_from_store(&store).await.unwrap();
        let buy_called = Arc::new(AtomicBool::new(false));
        let buy_flag = Arc::clone(&buy_called);
        handle_copy_with(
            copy_event(sender, token),
            route(token),
            &runtime,
            &store,
            addr(0),
            move |_request| {
                let buy_flag = Arc::clone(&buy_flag);
                async move {
                    buy_flag.store(true, Ordering::SeqCst);
                    Ok(ExecFill {
                        tokens: 100.0,
                        eth: 0.25,
                        tx_hash: B256::from([9; 32]),
                        price: 1.0,
                        attempt: None,
                    })
                }
            },
            |_position_id| async {},
        )
        .await
        .unwrap();
        assert!(buy_called.load(Ordering::SeqCst));
        assert_eq!(store.list_open_positions().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn handle_copy_uses_sender_buy_weth_override() {
        let sender = addr(1);
        let token = addr(2);
        let sender_buy_weth = 0.25;
        let default_buy_weth = 0.15;
        let (_db, store, runtime) = armed_runtime(sender, sender_buy_weth, default_buy_weth).await;
        let captured_eth_wei = Arc::new(std::sync::Mutex::new(None));
        let eth_flag = Arc::clone(&captured_eth_wei);

        handle_copy_with(
            copy_event(sender, token),
            route(token),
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

    #[test]
    fn copy_buy_weth_falls_back_to_header_when_row_is_zero() {
        let sender = leader(addr(1), 0.0);
        let defaults = GlobalDefaults {
            buy_weth: 0.016,
            ..GlobalDefaults::default()
        };
        assert!((copy_buy_weth(&sender, &defaults) - 0.016).abs() < 1e-12);
        let sender = leader(addr(1), 0.05);
        assert!((copy_buy_weth(&sender, &defaults) - 0.05).abs() < 1e-12);
    }
}
