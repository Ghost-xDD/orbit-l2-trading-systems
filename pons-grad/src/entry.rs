//! Fire path: prefetch on `launchToken`, buy on `createGraduatedPool` after slot0 init.

use crate::config::{Config, DEFAULT_MEME_HOOK};
use crate::detect::cache::PrefetchCache;
use crate::detect::create2::{is_poison_token, predict_launch_snapshot, LaunchPredict};
use crate::detect::factory::is_eth_pair;
use crate::detect::poolkey::{predicted_pool_key, LaunchSnapshot, PoolKey};
use crate::exec::factory::get_launched_token;
use crate::exec::v4::{buy_exact_eth_reserved, read_slot0_exec};
use crate::exec::ExecFill;
use crate::rebalance::{rebalance_ctx, spawn_try_rebalance_live as spawn_rebalance_task, RebalanceGate};
use crate::runtime::{GradPhase, RuntimeState};
use crate::store::{NewPosition, PositionMetroState, PositionStatus, Store};
use crate::types::{exit_profile_for_mode, ExitMode};
use crate::wallet::{fire_exec_rpc_url, WalletPool};
use crate::watcher::WatchEvent;
use alloy::primitives::{Address, B256, U256};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

pub const OPEN_CAP: usize = 3;
pub const SLOT0_WAIT: Duration = Duration::from_millis(2500);
pub const SLOT0_POLL: Duration = Duration::from_millis(80);
pub const DEFAULT_ENTRY_ETH: f64 = 0.003;
pub const DEFAULT_ENTRY_WEI: u128 = 3_000_000_000_000_000;
pub const DEFAULT_GAS_GWEI: f64 = 0.1;
const WEI_PER_ETH: f64 = 1e18;

#[derive(Clone, Default)]
pub struct InflightSet {
    inner: Arc<Mutex<HashSet<Address>>>,
}

pub struct InflightGuard {
    set: InflightSet,
    token: Address,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.set.inner.lock() {
            inner.remove(&self.token);
        }
    }
}

impl InflightSet {
    pub fn contains(&self, token: Address) -> bool {
        self.inner
            .lock()
            .expect("inflight lock poisoned")
            .contains(&token)
    }

    pub fn try_insert(&self, token: Address) -> Option<InflightGuard> {
        let mut inner = self.inner.lock().expect("inflight lock poisoned");
        if !inner.insert(token) {
            return None;
        }
        Some(InflightGuard {
            set: self.clone(),
            token,
        })
    }
}

#[derive(Clone, Default)]
pub struct PendingBuys {
    count: Arc<AtomicUsize>,
}

pub struct PendingBuyGuard {
    count: Arc<AtomicUsize>,
}

impl Drop for PendingBuyGuard {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}

impl PendingBuys {
    pub fn load(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    pub fn try_claim(&self, open_count: usize) -> Option<PendingBuyGuard> {
        loop {
            let pending = self.count.load(Ordering::SeqCst);
            if open_count.saturating_add(pending) >= OPEN_CAP {
                return None;
            }
            if self
                .count
                .compare_exchange(pending, pending + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Some(PendingBuyGuard {
                    count: Arc::clone(&self.count),
                });
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireSkipReason {
    NotEthPair,
    Cap3,
    AlreadyAttempted,
    Slot0Uninit,
    Unarmed,
    Killed,
    CacheMissRpc,
    BuyFail,
    NoWalletReady,
    UnsetSwapper,
}

impl FireSkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotEthPair => "not_eth_pair",
            Self::Cap3 => "cap_3",
            Self::AlreadyAttempted => "already_attempted",
            Self::Slot0Uninit => "slot0_uninit",
            Self::Unarmed => "unarmed",
            Self::Killed => "killed",
            Self::CacheMissRpc => "cache_miss_rpc",
            Self::BuyFail => "buy_fail",
            Self::NoWalletReady => "no-wallet-ready",
            Self::UnsetSwapper => "unset_swapper",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireDecision {
    Skip(FireSkipReason),
    Fire,
}

impl FireDecision {
    pub fn should_send(self) -> bool {
        matches!(self, Self::Fire)
    }

    pub fn skip_reason(self) -> Option<FireSkipReason> {
        match self {
            Self::Skip(reason) => Some(reason),
            Self::Fire => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FireGateInput {
    pub armed: bool,
    pub killed: bool,
    pub open_count: usize,
    pub attempted: bool,
    pub pair_token: Address,
    pub slot0_init: bool,
    pub cache_hit: bool,
    pub snapshot_ready: bool,
}

pub fn try_fire(input: &FireGateInput) -> FireDecision {
    if !input.armed {
        return FireDecision::Skip(FireSkipReason::Unarmed);
    }
    if input.killed {
        return FireDecision::Skip(FireSkipReason::Killed);
    }
    if input.attempted {
        return FireDecision::Skip(FireSkipReason::AlreadyAttempted);
    }
    if input.open_count >= OPEN_CAP {
        return FireDecision::Skip(FireSkipReason::Cap3);
    }
    if !input.snapshot_ready {
        return FireDecision::Skip(FireSkipReason::CacheMissRpc);
    }
    if !is_eth_pair(input.pair_token) {
        return FireDecision::Skip(FireSkipReason::NotEthPair);
    }
    if !input.slot0_init {
        return FireDecision::Skip(FireSkipReason::Slot0Uninit);
    }
    FireDecision::Fire
}

pub fn fire_pool_key(snap: LaunchSnapshot, hooks: Address) -> PoolKey {
    predicted_pool_key(snap, hooks)
}

pub fn decode_launch_snapshot(input: &[u8], original_deployer: Address) -> Option<LaunchSnapshot> {
    match predict_launch_snapshot(input, original_deployer)? {
        LaunchPredict::Snapshot(snap) => Some(snap),
        LaunchPredict::NotEthPair { .. } => None,
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn size_eth_to_wei(size_eth: f64) -> u128 {
    if !size_eth.is_finite() || size_eth <= 0.0 {
        return DEFAULT_ENTRY_WEI;
    }
    let wei = (size_eth * WEI_PER_ETH).round();
    if wei < 1.0 {
        1
    } else {
        wei as u128
    }
}

pub async fn wait_slot0_initialized<F, Fut>(mut probe: F, wait: Duration, poll: Duration) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let started = tokio::time::Instant::now();
    loop {
        if probe().await {
            return true;
        }
        if started.elapsed() >= wait {
            return false;
        }
        tokio::time::sleep(poll).await;
    }
}

#[derive(Debug, Clone)]
pub struct BuyCall {
    pub token: Address,
    pub eth_wei: u128,
    pub wallet: Address,
}

#[derive(Clone, Default)]
pub struct BuySpy {
    inner: Arc<Mutex<BuySpyInner>>,
}

#[derive(Default)]
struct BuySpyInner {
    calls: Vec<BuyCall>,
    fail: bool,
}

impl BuySpy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail(self) -> Self {
        self.inner.lock().expect("buy spy").fail = true;
        self
    }

    pub fn calls(&self) -> Vec<BuyCall> {
        self.inner.lock().expect("buy spy").calls.clone()
    }

    fn record(&self, call: BuyCall) -> bool {
        let mut inner = self.inner.lock().expect("buy spy");
        inner.calls.push(call);
        !inner.fail
    }
}

pub struct EventConsumer {
    pub cache: PrefetchCache,
    pub runtime: RuntimeState,
    pub store: Store,
    cfg: Option<Arc<Config>>,
    pub attempted: Arc<Mutex<HashSet<Address>>>,
    inflight: InflightSet,
    pending_buys: PendingBuys,
    pool: Option<Arc<WalletPool>>,
    rebalance_gate: Option<RebalanceGate>,
    buy_spy: Option<BuySpy>,
    launched_spy: Option<Arc<Mutex<HashMap<Address, LaunchSnapshot>>>>,
    open_count_override: Option<usize>,
    slot0_init_override: Option<bool>,
    #[allow(dead_code)]
    force_spawn: bool,
    #[allow(dead_code)]
    buy_hold: Option<Arc<tokio::sync::Notify>>,
    #[allow(dead_code)]
    slot0_hold: Option<Arc<tokio::sync::Notify>>,
    hold_arrived: Arc<AtomicUsize>,
}

impl EventConsumer {
    pub fn new(cache: PrefetchCache, runtime: RuntimeState, store: Store) -> Self {
        Self {
            cache,
            runtime,
            store,
            cfg: None,
            attempted: Arc::new(Mutex::new(HashSet::new())),
            inflight: InflightSet::default(),
            pending_buys: PendingBuys::default(),
            pool: None,
            rebalance_gate: None,
            buy_spy: None,
            launched_spy: None,
            open_count_override: None,
            slot0_init_override: None,
            force_spawn: false,
            buy_hold: None,
            slot0_hold: None,
            hold_arrived: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn with_config(mut self, cfg: Arc<Config>) -> Self {
        self.cfg = Some(cfg);
        self
    }

    pub fn with_pool(mut self, pool: Option<Arc<WalletPool>>) -> Self {
        self.pool = pool;
        self
    }

    pub fn with_rebalance_gate(mut self, gate: RebalanceGate) -> Self {
        self.rebalance_gate = Some(gate);
        self
    }

    pub fn with_buy_spy(mut self, spy: BuySpy) -> Self {
        self.buy_spy = Some(spy);
        self
    }

    pub async fn load_attempted(&mut self) -> Result<()> {
        *self.attempted.lock().expect("attempted") = self.store.load_attempted().await?;
        Ok(())
    }

    fn should_spawn_live(&self) -> bool {
        if self.force_spawn {
            return true;
        }
        self.buy_spy.is_none()
            && self.pool.is_some()
            && self
                .cfg
                .as_ref()
                .is_some_and(|c| !c.swapper_v4.is_zero() && !c.alchemy_exec.is_empty())
    }

    fn spawn_handle(&self) -> EventConsumer {
        EventConsumer {
            cache: self.cache.clone(),
            runtime: self.runtime.clone(),
            store: self.store.clone(),
            cfg: self.cfg.clone(),
            attempted: Arc::clone(&self.attempted),
            inflight: self.inflight.clone(),
            pending_buys: self.pending_buys.clone(),
            pool: self.pool.clone(),
            rebalance_gate: self.rebalance_gate.clone(),
            buy_spy: self.buy_spy.clone(),
            launched_spy: self.launched_spy.clone(),
            open_count_override: self.open_count_override,
            slot0_init_override: self.slot0_init_override,
            force_spawn: false,
            buy_hold: self.buy_hold.clone(),
            slot0_hold: self.slot0_hold.clone(),
            hold_arrived: Arc::clone(&self.hold_arrived),
        }
    }

    pub async fn handle(&mut self, event: WatchEvent) -> Result<Option<FireDecision>> {
        match event {
            WatchEvent::LaunchToken { from, input, .. } => {
                self.prefetch_launch(from, input.as_ref()).await?;
                Ok(None)
            }
            WatchEvent::CreatePool { token } => self.dispatch_create_pool(token).await,
            WatchEvent::Graduate { .. } => Ok(None),
        }
    }

    async fn prefetch_launch(&mut self, from: Address, input: &[u8]) -> Result<()> {
        match predict_launch_snapshot(input, from) {
            Some(LaunchPredict::NotEthPair { .. }) => {
                self.runtime
                    .record_skip(FireSkipReason::NotEthPair.as_str());
                return Ok(());
            }
            Some(LaunchPredict::Snapshot(snap)) => {
                if is_poison_token(snap.token) || !is_eth_pair(snap.pair_token) {
                    self.runtime
                        .record_skip(FireSkipReason::NotEthPair.as_str());
                    return Ok(());
                }
                self.cache.upsert_launch(snap, unix_now()).await?;
            }
            None => {
                tracing::debug!("launchToken CREATE2 miss; fire path may getLaunchedToken");
            }
        }
        Ok(())
    }

    async fn resolve_snapshot(&self, token: Address) -> Option<LaunchSnapshot> {
        if let Some(row) = self.cache.get_launch(token) {
            return Some(row.snap);
        }
        if let Some(spy) = &self.launched_spy {
            return spy.lock().ok()?.get(&token).copied();
        }
        let cfg = self.cfg.as_ref()?;
        get_launched_token(cfg, token).await.ok().flatten()
    }

    async fn dispatch_create_pool(&mut self, token: Address) -> Result<Option<FireDecision>> {
        if !self.should_spawn_live() {
            return Ok(Some(self.on_create_pool(token).await?));
        }
        self.runtime.record_detect(unix_now());
        if self
            .attempted
            .lock()
            .expect("attempted")
            .contains(&token)
            || self.store.is_attempted(token).await?
            || self.inflight.contains(token)
        {
            self.record_skip(token, FireSkipReason::AlreadyAttempted, false)
                .await?;
            return Ok(Some(FireDecision::Skip(FireSkipReason::AlreadyAttempted)));
        }
        let Some(guard) = self.inflight.try_insert(token) else {
            self.record_skip(token, FireSkipReason::AlreadyAttempted, false)
                .await?;
            return Ok(Some(FireDecision::Skip(FireSkipReason::AlreadyAttempted)));
        };
        let arrived_before = self.hold_arrived.load(Ordering::SeqCst);
        let mut task = self.spawn_handle();
        tokio::spawn(async move {
            let _guard = guard;
            if let Err(_err) = task.fire_create_pool(token).await {
                tracing::warn!(role = "entry", "create pool buy task failed");
            }
        });
        if self.buy_hold.is_some() {
            let arrived = Arc::clone(&self.hold_arrived);
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                while arrived.load(Ordering::SeqCst) <= arrived_before {
                    tokio::task::yield_now().await;
                }
            })
            .await;
        }
        Ok(None)
    }

    async fn on_create_pool(&mut self, token: Address) -> Result<FireDecision> {
        self.runtime.record_detect(unix_now());
        self.fire_create_pool(token).await
    }

    async fn fire_create_pool(&mut self, token: Address) -> Result<FireDecision> {
        if self
            .attempted
            .lock()
            .expect("attempted")
            .contains(&token)
            || self.store.is_attempted(token).await?
        {
            self.attempted.lock().expect("attempted").insert(token);
            self.record_skip(token, FireSkipReason::AlreadyAttempted, false)
                .await?;
            return Ok(FireDecision::Skip(FireSkipReason::AlreadyAttempted));
        }
        let boot = self.runtime.snapshot();
        if !boot.armed {
            self.record_skip(token, FireSkipReason::Unarmed, false)
                .await?;
            return Ok(FireDecision::Skip(FireSkipReason::Unarmed));
        }
        if boot.killed {
            self.record_skip(token, FireSkipReason::Killed, false)
                .await?;
            return Ok(FireDecision::Skip(FireSkipReason::Killed));
        }
        let cached_hit = self.cache.get_launch(token).is_some();
        let snap = self.resolve_snapshot(token).await;
        if let Some(snap) = snap {
            if !cached_hit {
                if !is_eth_pair(snap.pair_token) {
                    self.record_skip(token, FireSkipReason::NotEthPair, true)
                        .await?;
                    return Ok(FireDecision::Skip(FireSkipReason::NotEthPair));
                }
                let _ = self.cache.upsert_launch(snap, unix_now()).await;
                self.runtime.set_cache_hit(token, false);
            }
        }
        let snapshot_ready = snap.is_some();
        let pair_token = snap.map(|s| s.pair_token).unwrap_or(Address::ZERO);
        let slot0_init = self.slot0_initialized(snap.as_ref()).await;
        let open_count = self.open_count().await?;
        let runtime = self.runtime.snapshot();
        let input = FireGateInput {
            armed: runtime.armed,
            killed: runtime.killed,
            open_count,
            attempted: false,
            pair_token,
            slot0_init,
            cache_hit: cached_hit,
            snapshot_ready,
        };
        let decision = try_fire(&input);
        match decision {
            FireDecision::Skip(reason) => {
                let persist = matches!(
                    reason,
                    FireSkipReason::NotEthPair
                        | FireSkipReason::Slot0Uninit
                        | FireSkipReason::BuyFail
                        | FireSkipReason::AlreadyAttempted
                );
                self.record_skip(token, reason, persist).await?;
            }
            FireDecision::Fire => {
                let Some(snap) = snap else {
                    self.record_skip(token, FireSkipReason::CacheMissRpc, false)
                        .await?;
                    return Ok(FireDecision::Skip(FireSkipReason::CacheMissRpc));
                };
                match self.execute_buy(token, snap).await? {
                    FireDecision::Fire => {
                        self.cache.mark_seeded(token, unix_now()).await.ok();
                        self.runtime.set_launch_phase(token, GradPhase::Bought);
                    }
                    FireDecision::Skip(reason) => {
                        let persist = !matches!(
                            reason,
                            FireSkipReason::NoWalletReady
                                | FireSkipReason::Cap3
                                | FireSkipReason::UnsetSwapper
                        );
                        self.record_skip(token, reason, persist).await?;
                        return Ok(FireDecision::Skip(reason));
                    }
                }
            }
        }
        Ok(decision)
    }

    async fn execute_buy(&mut self, token: Address, snap: LaunchSnapshot) -> Result<FireDecision> {
        let eth_wei = size_eth_to_wei(self.runtime.snapshot().size_eth);
        let hooks = self
            .cfg
            .as_ref()
            .map(|cfg| cfg.meme_hook)
            .unwrap_or_else(|| DEFAULT_MEME_HOOK.parse().expect("meme hook"));
        let pool_key = fire_pool_key(snap, hooks);
        if let Some(hold) = &self.buy_hold {
            self.hold_arrived.fetch_add(1, Ordering::SeqCst);
            hold.notified().await;
        }
        let open = self.open_count().await?;
        let Some(_pending) = self.pending_buys.try_claim(open) else {
            return Ok(FireDecision::Skip(FireSkipReason::Cap3));
        };
        if let Some(spy) = &self.buy_spy {
            let wallet = if let Some(pool) = &self.pool {
                match pool.pick(U256::from(eth_wei)) {
                    Some(lane) => lane.slot.wallet.address,
                    None => return Ok(FireDecision::Skip(FireSkipReason::NoWalletReady)),
                }
            } else {
                Address::ZERO
            };
            let ok = spy.record(BuyCall {
                token,
                eth_wei,
                wallet,
            });
            if !ok {
                return Ok(FireDecision::Skip(FireSkipReason::BuyFail));
            }
            self.insert_fill(
                token,
                wallet,
                &pool_key,
                &ExecFill {
                    tokens: 100.0,
                    eth: eth_wei as f64 / WEI_PER_ETH,
                    tx_hash: B256::ZERO,
                    price: (eth_wei as f64 / WEI_PER_ETH) / 100.0,
                    attempt: None,
                },
            )
            .await?;
            self.runtime.record_submit(unix_now());
            self.mark_attempted(token, "bought").await?;
            return Ok(FireDecision::Fire);
        }

        let Some(pool) = self.pool.clone() else {
            return Ok(FireDecision::Skip(FireSkipReason::NoWalletReady));
        };
        let Some(cfg) = self.cfg.clone() else {
            return Ok(FireDecision::Skip(FireSkipReason::BuyFail));
        };
        let Some(lane) = pool.pick(U256::from(eth_wei)) else {
            return Ok(FireDecision::Skip(FireSkipReason::NoWalletReady));
        };
        if lane.slot.swapper.is_zero() {
            tracing::warn!(role = "exec", "SWAPPER_V4 is unset");
            return Ok(FireDecision::Skip(FireSkipReason::UnsetSwapper));
        }
        let wallet_addr = lane.slot.wallet.address;
        let send_guard = lane
            .send_guard
            .ok_or_else(|| anyhow::anyhow!("picked lane missing send guard"))?;
        let gas_gwei = self.runtime.snapshot().gas_gwei;
        let mut result = buy_exact_eth_reserved(
            cfg.as_ref(),
            lane.slot.swapper,
            lane.slot.cached_swapper_wei(),
            &lane.slot.wallet,
            &lane.slot.nonce,
            &self.runtime,
            &pool_key,
            eth_wei,
            1,
            gas_gwei,
            send_guard,
        )
        .await;
        if result.as_ref().err().is_some_and(|err| err.is_retryable()) {
            let reserved = lane.slot.send_lock.lock_owned().await;
            result = buy_exact_eth_reserved(
                cfg.as_ref(),
                lane.slot.swapper,
                lane.slot.cached_swapper_wei(),
                &lane.slot.wallet,
                &lane.slot.nonce,
                &self.runtime,
                &pool_key,
                eth_wei,
                1,
                gas_gwei,
                reserved,
            )
            .await;
        }
        let outcome = match result {
            Ok(fill) => {
                lane.slot
                    .apply_cached_swapper_spend(U256::from(eth_wei));
                self.insert_fill(token, wallet_addr, &pool_key, &fill)
                    .await?;
                self.runtime.record_submit(unix_now());
                self.mark_attempted(token, "bought").await?;
                FireDecision::Fire
            }
            Err(error) => {
                tracing::warn!(error = %error, role = "exec", "V4 buy failed");
                FireDecision::Skip(FireSkipReason::BuyFail)
            }
        };
        self.spawn_rebalance();
        Ok(outcome)
    }

    fn spawn_rebalance(&self) {
        let Some(pool) = self.pool.clone() else {
            return;
        };
        let Some(cfg) = self.cfg.clone() else {
            return;
        };
        let Some(gate) = self.rebalance_gate.clone() else {
            return;
        };
        spawn_rebalance_task(rebalance_ctx(
            pool,
            self.store.clone(),
            self.runtime.clone(),
            cfg,
            gate,
        ));
    }

    async fn insert_fill(
        &self,
        token: Address,
        wallet: Address,
        pool_key: &PoolKey,
        fill: &ExecFill,
    ) -> Result<()> {
        let pool_id = pool_key
            .derive_pool_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        let pool_key_json = serde_json::to_string(pool_key)?;
        let exit = exit_profile_for_mode(ExitMode::Metronome)?;
        let legs = vec![false; exit.tp_legs.len()];
        let id = self
            .store
            .insert_position(&NewPosition {
                token,
                sender: wallet,
                wallet_address: Some(wallet),
                pool_id,
                pool_key_json,
                detect_source: "feed".into(),
                entry_tx: Some(fill.tx_hash.to_string()),
                entry_price: fill.price,
                original_tokens: fill.tokens,
                remaining_tokens: fill.tokens,
                peak_price: fill.price,
                last_mark_price: fill.price,
                exit,
                legs_fired: legs,
                opened_at_unix: unix_now(),
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
                metro: PositionMetroState::default(),
            })
            .await?;
        self.store
            .insert_fill(
                id,
                "buy",
                fill.tokens,
                fill.eth,
                Some("entry"),
                Some(&fill.tx_hash.to_string()),
                unix_now(),
            )
            .await?;
        Ok(())
    }

    async fn record_skip(
        &mut self,
        token: Address,
        reason: FireSkipReason,
        persist_attempt: bool,
    ) -> Result<()> {
        self.runtime.record_skip(reason.as_str());
        self.runtime.set_launch_phase(token, GradPhase::Skipped);
        if persist_attempt {
            self.mark_attempted(token, reason.as_str()).await?;
        }
        Ok(())
    }

    async fn mark_attempted(&self, token: Address, reason: &str) -> Result<()> {
        self.attempted.lock().expect("attempted").insert(token);
        self.store.mark_attempted(token, unix_now(), reason).await
    }

    async fn open_count(&self) -> Result<usize> {
        if let Some(count) = self.open_count_override {
            return Ok(count);
        }
        Ok(self.store.list_open_positions().await?.len())
    }

    async fn slot0_initialized(&self, snap: Option<&LaunchSnapshot>) -> bool {
        if let Some(hold) = &self.slot0_hold {
            hold.notified().await;
        }
        if let Some(forced) = self.slot0_init_override {
            return forced;
        }
        let Some(cfg) = self.cfg.as_ref() else {
            return false;
        };
        let Some(snap) = snap else {
            return false;
        };
        let Ok(exec) = fire_exec_rpc_url(cfg) else {
            return false;
        };
        let key = fire_pool_key(*snap, cfg.meme_hook);
        let Some(pool_id) = key.derive_pool_id() else {
            return false;
        };
        let pool_manager = cfg.pool_manager;
        let exec = exec.to_string();
        wait_slot0_initialized(
            || async {
                match read_slot0_exec(exec.as_str(), pool_manager, pool_id).await {
                    Ok(slot) if slot.is_initialized() => true,
                    Ok(_) => false,
                    Err(_error) => {
                        tracing::debug!("exec slot0 read failed");
                        false
                    }
                }
            },
            SLOT0_WAIT,
            SLOT0_POLL,
        )
        .await
    }
}

pub async fn run_event_loop(mut rx: mpsc::Receiver<WatchEvent>, mut consumer: EventConsumer) {
    while let Some(event) = rx.recv().await {
        if let Err(error) = consumer.handle(event).await {
            tracing::warn!(?error, "event consumer failed");
        }
    }
}

pub async fn run_evict_loop(cache: PrefetchCache) {
    loop {
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        if let Err(error) = cache.evict_expired(unix_now()).await {
            tracing::warn!(?error, "periodic evict_expired failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::v4::buy_hop;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn eth_gate() -> FireGateInput {
        FireGateInput {
            armed: true,
            killed: false,
            open_count: 0,
            attempted: false,
            pair_token: Address::ZERO,
            slot0_init: true,
            cache_hit: true,
            snapshot_ready: true,
        }
    }

    fn token() -> Address {
        "0x1234567890123456789012345678901234567890"
            .parse()
            .unwrap()
    }

    fn meme_hook() -> Address {
        "0xe5e702641ea86f4ae6cc3cdaed2b886f976be044"
            .parse()
            .unwrap()
    }

    fn eth_snapshot() -> LaunchSnapshot {
        LaunchSnapshot {
            token: token(),
            curve: "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .unwrap(),
            pair_token: Address::ZERO,
            pool_fee: 0,
            tick_spacing: 200,
        }
    }

    #[test]
    fn cap_three_skips_with_reason_no_send() {
        let mut input = eth_gate();
        input.open_count = 3;
        let decision = try_fire(&input);
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::Cap3));
        assert!(!decision.should_send());
        assert_eq!(decision.skip_reason().unwrap().as_str(), "cap_3");
    }

    #[test]
    fn already_attempted_skips_no_send() {
        let mut input = eth_gate();
        input.attempted = true;
        let decision = try_fire(&input);
        assert_eq!(
            decision,
            FireDecision::Skip(FireSkipReason::AlreadyAttempted)
        );
        assert!(!decision.should_send());
    }

    #[test]
    fn uninit_slot0_skips_no_send() {
        let mut input = eth_gate();
        input.slot0_init = false;
        let decision = try_fire(&input);
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::Slot0Uninit));
        assert!(!decision.should_send());
    }

    #[test]
    fn non_eth_pair_skips_no_send() {
        let mut input = eth_gate();
        input.pair_token = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let decision = try_fire(&input);
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::NotEthPair));
        assert!(!decision.should_send());
    }

    #[test]
    fn unarmed_skips_no_send() {
        let mut input = eth_gate();
        input.armed = false;
        let decision = try_fire(&input);
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::Unarmed));
        assert!(!decision.should_send());
    }

    #[test]
    fn killed_skips_no_send() {
        let mut input = eth_gate();
        input.killed = true;
        let decision = try_fire(&input);
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::Killed));
        assert!(!decision.should_send());
    }

    #[test]
    fn cache_miss_rpc_skips_no_send() {
        let mut input = eth_gate();
        input.cache_hit = false;
        input.snapshot_ready = false;
        let decision = try_fire(&input);
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::CacheMissRpc));
        assert!(!decision.should_send());
    }

    #[test]
    fn all_gates_pass_fires() {
        let decision = try_fire(&eth_gate());
        assert_eq!(decision, FireDecision::Fire);
        assert!(decision.should_send());
    }

    #[test]
    fn buy_hop_includes_hook_on_predicted_key() {
        let key = fire_pool_key(eth_snapshot(), meme_hook());
        assert_eq!(key.hooks, meme_hook());
        let hop = buy_hop(&key).unwrap();
        assert_eq!(hop.hooks, meme_hook());
        assert_eq!(hop.tickSpacing.as_i32(), 200);
    }

    #[test]
    fn fire_path_slot0_and_buy_use_exec_provider() {
        let entry_src = include_str!("entry.rs");
        let v4_src = include_str!("exec/v4.rs");
        assert!(
            v4_src.contains("exec_provider") || entry_src.contains("exec_provider"),
            "slot0/buy must use exec_provider"
        );
        assert!(
            v4_src.contains("exec_rpc_url")
                || entry_src.contains("exec_rpc_url")
                || entry_src.contains("fire_exec_rpc_url"),
            "slot0/buy must use exec_rpc_url"
        );
        assert!(v4_src.contains("pick_send_rpc"));
    }

    #[test]
    fn default_entry_size_is_three_milli_eth() {
        assert!((DEFAULT_ENTRY_ETH - 0.003).abs() < 1e-12);
        assert_eq!(DEFAULT_ENTRY_WEI, 3_000_000_000_000_000);
    }

    #[tokio::test]
    async fn wait_slot0_first_probe_immediate_success() {
        let calls = AtomicUsize::new(0);
        let ok = wait_slot0_initialized(
            || async {
                calls.fetch_add(1, Ordering::SeqCst);
                true
            },
            SLOT0_WAIT,
            SLOT0_POLL,
        )
        .await;
        assert!(ok);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn wait_slot0_retries_until_init() {
        let calls = AtomicUsize::new(0);
        let ok = wait_slot0_initialized(
            || async {
                calls.fetch_add(1, Ordering::SeqCst) >= 2
            },
            Duration::from_millis(400),
            Duration::from_millis(1),
        )
        .await;
        assert!(ok);
        assert!(calls.load(Ordering::SeqCst) >= 3);
    }

    #[tokio::test]
    async fn wait_slot0_timeout_returns_false() {
        let calls = AtomicUsize::new(0);
        let ok = wait_slot0_initialized(
            || async {
                calls.fetch_add(1, Ordering::SeqCst);
                false
            },
            Duration::from_millis(20),
            Duration::from_millis(5),
        )
        .await;
        assert!(!ok);
        assert!(calls.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn slot0_wait_budget_is_two_and_a_half_seconds() {
        assert_eq!(SLOT0_WAIT, Duration::from_millis(2500));
        assert_eq!(SLOT0_POLL, Duration::from_millis(80));
    }

    #[test]
    fn inflight_rejects_duplicate_token() {
        let set = InflightSet::default();
        let token = token();
        let other: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let first = set.try_insert(token).expect("first insert");
        assert!(set.contains(token));
        assert!(set.try_insert(token).is_none());
        assert!(set.try_insert(other).is_some());
        drop(first);
        assert!(!set.contains(token));
        assert!(set.try_insert(token).is_some());
    }

    #[test]
    fn pending_buys_cas_caps_at_open_plus_pending() {
        let pending = PendingBuys::default();
        let a = pending.try_claim(2).expect("open=2 pending=0");
        assert_eq!(pending.load(), 1);
        assert!(pending.try_claim(2).is_none(), "open+pending must hit cap 3");
        drop(a);
        assert_eq!(pending.load(), 0);
        assert!(pending.try_claim(3).is_none(), "open=3 is already full");
        let b = pending.try_claim(0).expect("open=0");
        let c = pending.try_claim(0).expect("pending=1");
        let d = pending.try_claim(0).expect("pending=2");
        assert!(pending.try_claim(0).is_none());
        drop((b, c, d));
        assert_eq!(pending.load(), 0);
    }

    fn packed_launch_input(snap: LaunchSnapshot) -> alloy::primitives::Bytes {
        let mut input = crate::detect::factory::PONS_V2_LAUNCH.to_vec();
        for addr in [snap.token, snap.curve, snap.pair_token] {
            input.extend_from_slice(&[0u8; 12]);
            input.extend_from_slice(addr.as_slice());
        }
        input.extend_from_slice(&alloy::primitives::U256::from(snap.pool_fee).to_be_bytes::<32>());
        let tick = alloy::primitives::I256::try_from(snap.tick_spacing).unwrap();
        input.extend_from_slice(&tick.to_be_bytes::<32>());
        alloy::primitives::Bytes::from(input)
    }

    fn goodnight_input() -> alloy::primitives::Bytes {
        let hex = include_str!("detect/testdata/goodnight.launch.hex").trim();
        let bytes = alloy::primitives::hex::decode(hex.trim_start_matches("0x")).unwrap();
        alloy::primitives::Bytes::from(bytes)
    }

    fn goodnight_from() -> Address {
        "0x3bbcac14d26ed047ea8239bdfc1b54612890dc4f"
            .parse()
            .unwrap()
    }

    fn goodnight_token() -> Address {
        "0x8d59c1ffde1df0a687b53739ed9a20dece2d6b1c"
            .parse()
            .unwrap()
    }

    fn goodnight_curve() -> Address {
        "0x6621f70872b35384b153c8c24b677b940b94a521"
            .parse()
            .unwrap()
    }

    fn poison_0x60() -> Address {
        "0x0000000000000000000000000000000000000060"
            .parse()
            .unwrap()
    }

    async fn test_consumer() -> EventConsumer {
        let store = crate::store::Store::open_temp().await.unwrap();
        let runtime = crate::runtime::RuntimeState::new();
        EventConsumer::new(
            crate::detect::cache::PrefetchCache::new(store.clone(), runtime.clone()),
            runtime,
            store,
        )
    }

    #[test]
    fn packed_launch_calldata_is_not_a_snapshot() {
        let snap = eth_snapshot();
        assert!(
            decode_launch_snapshot(packed_launch_input(snap).as_ref(), Address::from([1; 20]))
                .is_none()
        );
    }

    #[tokio::test]
    async fn live_abi_launch_prefetches_create2_token_not_0x60() {
        let mut consumer = test_consumer().await;
        consumer
            .handle(crate::watcher::WatchEvent::LaunchToken {
                from: goodnight_from(),
                input: goodnight_input(),
                tx_hash: alloy::primitives::B256::ZERO,
            })
            .await
            .unwrap();
        assert!(consumer.cache.get_launch(poison_0x60()).is_none());
        let got = consumer.cache.get_launch(goodnight_token()).unwrap();
        assert_eq!(got.snap.token, goodnight_token());
        assert_eq!(got.snap.curve, goodnight_curve());
        assert_eq!(got.snap.pair_token, Address::ZERO);
        assert_eq!(got.snap.tick_spacing, 200);
        assert_eq!(got.snap.pool_fee, 0);
    }

    #[tokio::test]
    async fn packed_0x60_launch_is_not_cached() {
        let mut consumer = test_consumer().await;
        let mut snap = eth_snapshot();
        snap.token = poison_0x60();
        consumer
            .handle(crate::watcher::WatchEvent::LaunchToken {
                from: goodnight_from(),
                input: packed_launch_input(snap),
                tx_hash: alloy::primitives::B256::ZERO,
            })
            .await
            .unwrap();
        assert!(consumer.cache.get_launch(poison_0x60()).is_none());
        assert!(consumer.cache.get_launch(goodnight_token()).is_none());
    }

    #[tokio::test]
    async fn create_pool_unarmed_records_unarmed_skip_no_send() {
        let mut consumer = test_consumer().await;
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();

        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::Unarmed));
        assert!(!decision.should_send());
        assert_eq!(
            consumer.runtime.snapshot().last_skip_reason.as_deref(),
            Some("unarmed")
        );
        assert!(
            !consumer
                .attempted
                .lock()
                .expect("attempted")
                .contains(&snap.token)
        );
    }

    #[tokio::test]
    async fn create_pool_cache_miss_records_cache_miss_rpc() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        let token = token();
        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::CacheMissRpc));
        assert_eq!(
            consumer.runtime.snapshot().last_skip_reason.as_deref(),
            Some("cache_miss_rpc")
        );
    }

    #[tokio::test]
    async fn create_pool_cap_3_records_cap_3_without_marking_attempted() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();
        consumer.open_count_override = Some(3);

        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::Cap3));
        assert!(
            !consumer
                .attempted
                .lock()
                .expect("attempted")
                .contains(&snap.token)
        );
    }

    #[tokio::test]
    async fn fire_path_invokes_send_and_inserts_position() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        let spy = BuySpy::new();
        consumer.buy_spy = Some(spy.clone());
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();

        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, FireDecision::Fire);
        assert_eq!(spy.calls().len(), 1);
        assert_eq!(spy.calls()[0].token, snap.token);
        assert_eq!(spy.calls()[0].eth_wei, DEFAULT_ENTRY_WEI);
        assert_ne!(
            consumer.runtime.snapshot().last_skip_reason.as_deref(),
            Some("buy_fail")
        );
        assert!(
            consumer
                .attempted
                .lock()
                .expect("attempted")
                .contains(&snap.token)
        );
        assert_eq!(consumer.store.list_open_positions().await.unwrap().len(), 1);
        assert!(consumer.store.is_attempted(snap.token).await.unwrap());
        let stats = consumer.store.today_fill_stats().await.unwrap();
        assert_eq!(stats.buys, 1);
        assert!(consumer.runtime.snapshot().detect_to_submit_ms.is_some());
    }

    #[tokio::test]
    async fn fire_size_follows_runtime_size_eth() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.runtime.set_size_eth(0.009);
        consumer.slot0_init_override = Some(true);
        let spy = BuySpy::new();
        consumer.buy_spy = Some(spy.clone());
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();
        consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap();
        assert_eq!(spy.calls()[0].eth_wei, size_eth_to_wei(0.009));
    }

    #[tokio::test]
    async fn create_pool_cache_miss_recovers_via_get_launched_token_spy() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        let spy = BuySpy::new();
        consumer.buy_spy = Some(spy.clone());
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));
        let snap = eth_snapshot();
        consumer.launched_spy = Some(Arc::new(Mutex::new(HashMap::from([(snap.token, snap)]))));
        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, FireDecision::Fire);
        assert_eq!(spy.calls().len(), 1);
    }

    #[tokio::test]
    async fn launch_token_decode_miss_does_not_cache() {
        let mut consumer = test_consumer().await;
        consumer
            .handle(crate::watcher::WatchEvent::LaunchToken {
                from: goodnight_from(),
                input: alloy::primitives::Bytes::from(
                    crate::detect::factory::PONS_V2_LAUNCH.to_vec(),
                ),
                tx_hash: B256::from([7u8; 32]),
            })
            .await
            .unwrap();
        assert!(consumer.cache.get_launch(goodnight_token()).is_none());
        assert!(consumer.cache.get_launch(poison_0x60()).is_none());
        assert!(consumer.cache.get_launch(token()).is_none());
    }

    #[tokio::test]
    async fn unset_swapper_skips_buy_without_marking_attempted() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        let mut cfg = crate::config::test_rpc_cfg();
        cfg.swapper_v4 = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        cfg.swapper_v4s = vec![cfg.swapper_v4];
        consumer.cfg = Some(Arc::new(cfg));
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slot(
            Address::ZERO,
        )));
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();

        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::UnsetSwapper));
        assert!(
            !consumer
                .attempted
                .lock()
                .expect("attempted")
                .contains(&snap.token)
        );
        assert!(!consumer.store.is_attempted(snap.token).await.unwrap());
    }

    #[test]
    fn execute_buy_does_not_refresh_pool_balances() {
        let prod = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        assert!(
            !prod.contains("refresh_balances"),
            "fire path must not eth_getBalance the pool"
        );
    }

    #[tokio::test]
    async fn swapper_cache_miss_skips_without_persist() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        let mut cfg = crate::config::test_rpc_cfg();
        cfg.swapper_v4 = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        cfg.swapper_v4s = vec![cfg.swapper_v4];
        consumer.cfg = Some(Arc::new(cfg));
        let pool = crate::wallet::WalletPool::from_test_slots(1);
        pool.set_test_swapper_wei(0, None);
        consumer.pool = Some(Arc::new(pool));
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();

        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::NoWalletReady));
        assert!(
            !consumer
                .attempted
                .lock()
                .expect("attempted")
                .contains(&snap.token)
        );
        assert!(!consumer.store.is_attempted(snap.token).await.unwrap());
    }

    #[test]
    fn v4_native_in_float_uses_passed_cache_not_runtime() {
        let prod = include_str!("exec/v4.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("v4 production");
        assert!(prod.contains("swapper_float"));
        assert!(!prod.contains("runtime.snapshot().swapper_wei"));
        assert!(
            !prod.contains("float read:"),
            "pre-sign native-in must not RPC get_balance"
        );
    }

    #[test]
    fn buy_and_sell_take_slot_swapper_not_cfg() {
        let prod = include_str!("exec/v4.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("v4 production");
        assert!(!prod.contains("let swapper = cfg.swapper_v4"));
        assert!(prod.contains("if swapper.is_zero()"));
    }

    #[test]
    fn execute_buy_source_uses_slot_swapper_and_debits_slot() {
        let prod = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        assert!(prod.contains("lane.slot.swapper"));
        assert!(prod.contains("apply_cached_swapper_spend"));
        assert!(!prod.contains("swapper_ready"));
        assert!(!prod.contains("runtime.snapshot().swapper_wei"));
        assert!(!prod.contains("set_swapper_wei"));
    }

    #[test]
    fn flatten_source_passes_slot_swapper() {
        let prod = include_str!("position/manager.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("manager production");
        assert!(prod.contains("slot.swapper"));
        assert!(!prod.contains("cfg.swapper_v4"));
    }

    #[test]
    fn runtime_has_no_global_swapper_wei() {
        let prod = include_str!("runtime.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("runtime production");
        assert!(!prod.contains("swapper_wei"));
        assert!(!prod.contains("set_swapper_wei"));
        assert!(!prod.contains("apply_cached_swapper_spend"));
    }

    #[test]
    fn fire_path_spawns_rebalance_and_does_not_await_it() {
        let src = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        assert!(src.contains("spawn_try_rebalance_live"));
        assert!(
            !src.contains("try_rebalance_live("),
            "buy path must spawn, not await rebalance"
        );
    }

    #[test]
    fn live_buy_failures_log_error_message_only() {
        let prod = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        assert!(prod.contains("error = %error"));
        assert!(prod.contains("V4 buy failed"));
        assert!(!prod.contains("url ="));
        assert!(!prod.contains("HOT_WALLET"));
        assert!(
            !prod.contains("launch_snapshot_from_receipt"),
            "prefetch must not receipt; CREATE2 is the launch path"
        );
    }

    #[tokio::test]
    async fn persist_attempted_survives_new_consumer() {
        let store = crate::store::Store::open_temp().await.unwrap();
        let runtime = crate::runtime::RuntimeState::new();
        let cache = crate::detect::cache::PrefetchCache::new(store.clone(), runtime.clone());
        let mut first = EventConsumer::new(cache.clone(), runtime.clone(), store.clone());
        first.runtime.set_armed(true);
        first.slot0_init_override = Some(true);
        first.buy_spy = Some(BuySpy::new().fail());
        first.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));
        let snap = eth_snapshot();
        first
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();
        first
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap();
        assert!(store.is_attempted(snap.token).await.unwrap());

        let mut second = EventConsumer::new(cache, runtime, store);
        second.load_attempted().await.unwrap();
        second.runtime.set_armed(true);
        second.slot0_init_override = Some(true);
        let spy = BuySpy::new();
        second.buy_spy = Some(spy.clone());
        second.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));
        let decision = second
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            decision,
            FireDecision::Skip(FireSkipReason::AlreadyAttempted)
        );
        assert!(spy.calls().is_empty());
    }

    #[test]
    fn live_create_pool_spawns_and_does_not_await_buy() {
        let prod = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        assert!(prod.contains("tokio::spawn"));
        assert!(prod.contains("dispatch_create_pool") || prod.contains("should_spawn_live"));
        assert!(
            !prod.contains("WatchEvent::CreatePool { token } => Ok(Some(self.on_create_pool(token).await?))"),
            "live CreatePool must not await on_create_pool on the event loop"
        );
    }

    #[tokio::test]
    async fn spy_create_pool_still_returns_decision() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        let spy = BuySpy::new();
        consumer.buy_spy = Some(spy.clone());
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();
        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap();
        assert_eq!(decision, Some(FireDecision::Fire));
        assert_eq!(spy.calls().len(), 1);
    }

    #[tokio::test]
    async fn live_create_pool_handle_returns_before_buy() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        consumer.force_spawn = true;
        let hold = Arc::new(tokio::sync::Notify::new());
        consumer.buy_hold = Some(hold.clone());
        let spy = BuySpy::new();
        consumer.buy_spy = Some(spy.clone());
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();

        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap();
        assert!(decision.is_none(), "spawned; do not await receipt");
        assert!(spy.calls().is_empty(), "buy still held");
        assert!(consumer.inflight.contains(snap.token));

        let again = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap();
        assert_eq!(
            again,
            Some(FireDecision::Skip(FireSkipReason::AlreadyAttempted))
        );

        hold.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if !spy.calls().is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("held buy should finish after notify");
        assert_eq!(spy.calls().len(), 1);
    }

    #[tokio::test]
    async fn two_tokens_spawn_without_serializing_on_hold() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        consumer.force_spawn = true;
        let hold = Arc::new(tokio::sync::Notify::new());
        consumer.buy_hold = Some(hold.clone());
        let spy = BuySpy::new();
        consumer.buy_spy = Some(spy.clone());
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));

        let a = eth_snapshot();
        let mut b = eth_snapshot();
        b.token = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .parse()
            .unwrap();
        consumer.cache.upsert_launch(a, 1_700_000_000).await.unwrap();
        consumer.cache.upsert_launch(b, 1_700_000_000).await.unwrap();

        assert!(consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: a.token })
            .await
            .unwrap()
            .is_none());
        assert!(consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: b.token })
            .await
            .unwrap()
            .is_none());
        assert!(spy.calls().is_empty());
        hold.notify_waiters();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if spy.calls().len() >= 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both buys");
        assert_eq!(spy.calls().len(), 2);
    }

    #[tokio::test]
    async fn open_two_two_tokens_second_hits_cap_without_persist() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        consumer.open_count_override = Some(2);
        consumer.force_spawn = true;
        let hold = Arc::new(tokio::sync::Notify::new());
        consumer.buy_hold = Some(hold.clone());
        let spy = BuySpy::new();
        consumer.buy_spy = Some(spy.clone());
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(2)));

        let a = eth_snapshot();
        let mut b = eth_snapshot();
        b.token = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .parse()
            .unwrap();
        consumer.cache.upsert_launch(a, 1_700_000_000).await.unwrap();
        consumer.cache.upsert_launch(b, 1_700_000_000).await.unwrap();

        assert!(consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: a.token })
            .await
            .unwrap()
            .is_none());
        assert!(consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: b.token })
            .await
            .unwrap()
            .is_none());

        hold.notify_waiters();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if spy.calls().len() == 1
                    && consumer.runtime.snapshot().last_skip_reason.as_deref() == Some("cap_3")
                {
                    let fired = spy.calls()[0].token;
                    if consumer.store.is_attempted(fired).await.unwrap() {
                        break;
                    }
                }
                if spy.calls().len() > 1 {
                    panic!("both buys sent under cap 3");
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("one fire, one cap_3");

        assert_eq!(spy.calls().len(), 1);
        let fired = spy.calls()[0].token;
        let capped = if fired == a.token { b.token } else { a.token };
        assert!(consumer.store.is_attempted(fired).await.unwrap());
        assert!(!consumer.store.is_attempted(capped).await.unwrap());
    }

    #[test]
    fn execute_buy_claims_pending_before_pick() {
        let prod = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        let claim = prod.find("try_claim").expect("pending claim");
        let pick = prod.find("pool.pick(").expect("pick");
        assert!(claim < pick, "cap seat before send lock");
    }

    #[tokio::test]
    async fn slot0_timeout_persists_uninit() {
        let store = crate::store::Store::open_temp().await.unwrap();
        let runtime = crate::runtime::RuntimeState::new();
        let cache = crate::detect::cache::PrefetchCache::new(store.clone(), runtime.clone());
        let mut consumer = EventConsumer::new(cache, runtime, store.clone());
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(false);
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();
        let decision = consumer
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::Slot0Uninit));
        assert!(store.is_attempted(snap.token).await.unwrap());

        let mut second = EventConsumer::new(
            crate::detect::cache::PrefetchCache::new(store.clone(), consumer.runtime.clone()),
            consumer.runtime.clone(),
            store,
        );
        second.load_attempted().await.unwrap();
        second.runtime.set_armed(true);
        second.slot0_init_override = Some(true);
        let spy = BuySpy::new();
        second.buy_spy = Some(spy.clone());
        let decision = second
            .handle(crate::watcher::WatchEvent::CreatePool { token: snap.token })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            decision,
            FireDecision::Skip(FireSkipReason::AlreadyAttempted)
        );
        assert!(spy.calls().is_empty());
    }

    #[test]
    fn slot0_live_path_uses_wait_helper_not_five_attempts() {
        let prod = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        assert!(prod.contains("wait_slot0_initialized"));
        assert!(
            !prod.contains("for attempt in 0..5"),
            "5-attempt slot0 loop must die"
        );
    }

    #[test]
    fn fire_create_pool_refreshes_gate_after_slot0() {
        let prod = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        let fn_start = prod.find("async fn fire_create_pool").expect("fire_create_pool");
        let fn_body = &prod[fn_start..];
        let slot0_line = fn_body
            .find("let slot0_init = self.slot0_initialized")
            .expect("slot0_init assignment");
        let after_slot0 = &fn_body[slot0_line..];
        let open_count = after_slot0
            .find("let open_count = self.open_count()")
            .expect("post-slot0 open_count");
        let snapshot = after_slot0
            .find("let runtime = self.runtime.snapshot()")
            .expect("post-slot0 runtime.snapshot");
        assert!(
            open_count < snapshot,
            "runtime.snapshot must follow open_count after slot0_initialized"
        );
    }

    #[tokio::test]
    async fn disarm_during_slot0_wait_skips_unarmed_no_buy() {
        let mut consumer = test_consumer().await;
        consumer.runtime.set_armed(true);
        consumer.slot0_init_override = Some(true);
        let hold = Arc::new(tokio::sync::Notify::new());
        consumer.slot0_hold = Some(hold.clone());
        let spy = BuySpy::new();
        consumer.buy_spy = Some(spy.clone());
        consumer.pool = Some(Arc::new(crate::wallet::WalletPool::from_test_slots(1)));
        let snap = eth_snapshot();
        consumer
            .cache
            .upsert_launch(snap, 1_700_000_000)
            .await
            .unwrap();
        let store = consumer.store.clone();
        let runtime = consumer.runtime.clone();
        let token = snap.token;

        let task = tokio::spawn(async move {
            consumer
                .handle(crate::watcher::WatchEvent::CreatePool { token })
                .await
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        runtime.set_armed(false);
        hold.notify_one();

        let decision = task
            .await
            .expect("handle task")
            .expect("handle ok")
            .expect("create pool decision");
        assert_eq!(decision, FireDecision::Skip(FireSkipReason::Unarmed));
        assert!(spy.calls().is_empty());
        assert!(!store.is_attempted(snap.token).await.unwrap());
        assert_eq!(
            runtime.snapshot().last_skip_reason.as_deref(),
            Some("unarmed")
        );
    }

    #[test]
    fn spawn_task_errors_are_static() {
        let prod = include_str!("entry.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("entry production");
        assert!(
            prod.contains("create pool buy task failed") || prod.contains("create-pool buy failed")
        );
    }
}
