pub mod decode;
pub mod freshness;
pub mod health;
pub mod ingress;

pub use crate::detect::ix::PoolOp;
pub use decode::{decode_tx, decode_tx_with, Decoded};
pub use freshness::{
    advance_live_head, allow_entry_buy, is_fresh, recovery_from_slot, slot_lag,
    MAX_ENTRY_LAG_SLOTS, RECOVERY_REWIND_SLOTS,
};
pub use health::{
    lag_streak_after, next_backoff, note_activity, should_replace_for_lag, slot_lag_vs_endpoint,
    unix_secs_now, FeedHealth, FeedStatus, BACKOFF_MAX, BACKOFF_MIN, CLIENT_PING_EVERY,
    LAG_REPLACE_SLOTS, LAG_REPLACE_STREAK, STREAM_STALL, UNARY_SLOT_EVERY,
};
pub use ingress::*;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use solana_sdk::pubkey::Pubkey;
use tokio::sync::{mpsc, Mutex};
use yellowstone_grpc_client::{ClientTlsConfig, GeyserGrpcClient};
use yellowstone_grpc_proto::prelude::{
    subscribe_update::UpdateOneof, CommitmentLevel, SubscribeRequest, SubscribeRequestFilterSlots,
    SubscribeRequestFilterTransactions, SubscribeRequestPing, SubscribeUpdate,
    SubscribeUpdateTransactionInfo,
};

use crate::constants::DBC;
use crate::detect::PackRoster;
use crate::entry::on_decoded;
use crate::exec::live::PoolCache;
use crate::exec::SwapExec;
use crate::follow::{apply_pin, seed_launcher, FollowState, HopKnobs};
use crate::runtime::RuntimeState;
use crate::store::{Store, TapeRow};

/// Cap enabled pack wallets in account_include (spec §5).
pub const PACK_WALLET_CAP: usize = 32;
#[allow(dead_code)]
const DISPATCH_CAP: usize = 256;
pub const SEEN_SIG_CAP: usize = 4096;

/// Idle include: DBC + leftover hot + enabled pack wallets. Never PumpSwap / CP.
pub fn subscribe_accounts(follow: &FollowState, pack_keys: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(1 + follow.hot.len() + pack_keys.len().min(PACK_WALLET_CAP));
    out.push(DBC.to_owned());
    for w in &follow.hot {
        let s = w.pubkey.to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    for key in pack_keys.iter().take(PACK_WALLET_CAP) {
        if !out.contains(key) {
            out.push(key.clone());
        }
    }
    out
}

pub fn pack_wallet_keys(roster: &PackRoster) -> Vec<String> {
    let mut out = Vec::new();
    for pack in roster.packs.iter().filter(|p| p.enabled) {
        for pair in &pack.opener_pairs {
            for pk in [pair.a, pair.b] {
                let s = pk.to_string();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
        for grind in &pack.grind_wallets {
            let s = grind.to_string();
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out.truncate(PACK_WALLET_CAP);
    out
}

pub fn stall_after(last_slot_at: Instant, now: Instant, timeout: Duration) -> bool {
    now.saturating_duration_since(last_slot_at) >= timeout
}

/// Replay from `from_slot` is catchup until `slot` reaches the live tip.
/// Unknown tip fails closed (catchup) so we do not buy replay as live.
pub fn is_catchup(from_slot: Option<u64>, live_tip: Option<u64>, slot: u64) -> bool {
    if from_slot.is_none() {
        return false;
    }
    match live_tip {
        Some(tip) => slot < tip,
        None => true,
    }
}

/// Once live (`slot >= tip`), stay live unless `live_tip` is
/// known and this `slot` is still behind it. Unknown tip stays catchup.
pub fn catchup_after_tx(
    currently_catchup: bool,
    from_slot: Option<u64>,
    live_tip: Option<u64>,
    slot: u64,
) -> bool {
    if from_slot.is_none() {
        return false;
    }
    if !currently_catchup {
        return matches!(live_tip, Some(tip) if slot < tip);
    }
    is_catchup(from_slot, live_tip, slot)
}

/// Bounded ingress signature set. `admit` is true on first sight (keep), false on dup (drop).
pub struct SeenSignatures {
    cap: usize,
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl SeenSignatures {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            order: VecDeque::new(),
            set: HashSet::new(),
        }
    }

    pub fn admit(&mut self, sig: &str) -> bool {
        if self.set.contains(sig) {
            return false;
        }
        if self.order.len() >= self.cap {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        self.set.insert(sig.to_owned());
        self.order.push_back(sig.to_owned());
        true
    }
}

/// Dashboard-findable gap row. `kind=yellowstone_gap`, `reason=from..to <duration>`.
pub fn yellowstone_gap_tape(from_slot: u64, to_slot: u64, duration: Duration) -> TapeRow {
    TapeRow {
        kind: "yellowstone_gap".to_owned(),
        reason: format!("{from_slot}..{to_slot} {}ms", duration.as_millis()),
        mint: None,
    }
}

/// Stall gap is a point, not connect-time live tip. from=to=last_slot (or from_slot).
pub fn stall_gap_slots(last_slot: Option<u64>, from_slot: Option<u64>) -> (u64, u64) {
    let slot = last_slot.or(from_slot).unwrap_or(0);
    (slot, slot)
}

pub async fn load_or_seed_follow(
    store: &Store,
    seed: Option<&str>,
    now: i64,
) -> Result<FollowState> {
    let (follow, pin) = store.load_follow().await?;
    if !follow.hot.is_empty() {
        return Ok(FollowState {
            hot: follow.hot,
            pin,
        });
    }
    let Some(raw) = seed.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(FollowState {
            hot: Vec::new(),
            pin,
        });
    };
    let pk: Pubkey = raw.parse().context("BATON_SEED is not a valid pubkey")?;
    let mut seeded = seed_launcher(pk, now);
    seeded.pin = pin;
    store.save_follow(&seeded).await?;
    Ok(seeded)
}

/// Reconnect must not wipe follow or armed rows. This function is the policy hook.
pub fn keep_follow_on_drop(follow: &FollowState) -> FollowState {
    follow.clone()
}

/// Never-completing future: empty `YELLOWSTONE_ENDPOINT` must not complete `select!`.
pub fn park_empty_yellowstone() -> impl std::future::Future<Output = Result<()>> {
    std::future::pending()
}

pub fn subscribe_request(accounts: &[String], from_slot: Option<u64>) -> SubscribeRequest {
    let mut slots = HashMap::new();
    slots.insert(
        "heartbeat".to_owned(),
        SubscribeRequestFilterSlots {
            filter_by_commitment: Some(true),
            interslot_updates: Some(false),
        },
    );
    let mut dbc = Vec::new();
    let mut packs = Vec::new();
    for account in accounts {
        if account == DBC {
            dbc.push(account.clone());
        } else {
            packs.push(account.clone());
        }
    }
    let mut transactions = HashMap::new();
    if !dbc.is_empty() {
        transactions.insert("dbc".to_owned(), tx_include_filter(dbc));
    }
    if !packs.is_empty() {
        transactions.insert("packs".to_owned(), tx_include_filter(packs));
    }
    SubscribeRequest {
        slots,
        transactions,
        commitment: Some(CommitmentLevel::Processed as i32),
        from_slot,
        ..Default::default()
    }
}

/// Primary live socket: never catchup. Recovery sidecar uses `from_slot` separately.
pub fn primary_subscribe_request(accounts: &[String]) -> SubscribeRequest {
    subscribe_request(accounts, None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryPlan {
    pub accounts: Vec<String>,
    pub from_slot: u64,
    pub until_slot: u64,
}

/// Widest window recovery will replay (~3.4min). A stale crash checkpoint can sit
/// hours behind the tip; without this the sidecar would replay the whole interval.
pub const MAX_RECOVERY_SPAN_SLOTS: u64 = 512;

/// The hole a drop leaves is `[captured_live_head + 1, resume_slot]` — the slots
/// that elapsed while no socket was open — plus a rewind for txs still in flight
/// at `captured_live_head`. `resume_slot` is the first slot the reconnected
/// primary delivered, so the two windows meet with no sliver between them.
pub fn recovery_plan_after_reconnect(
    accounts: &[String],
    captured_live_head: u64,
    resume_slot: u64,
    first_available: Option<u64>,
) -> Option<RecoveryPlan> {
    let rewound = recovery_from_slot(captured_live_head, first_available);
    let from_slot = rewound.max(resume_slot.saturating_sub(MAX_RECOVERY_SPAN_SLOTS));
    if from_slot >= resume_slot {
        return None;
    }
    Some(RecoveryPlan {
        accounts: accounts.to_vec(),
        from_slot,
        until_slot: resume_slot,
    })
}

pub fn added_accounts(next: &[String], subscribed: &[String]) -> Vec<String> {
    next.iter()
        .filter(|a| !subscribed.contains(a))
        .cloned()
        .collect()
}

pub fn recovery_plan_after_account_growth(
    subscribed: &[String],
    next: &[String],
    captured_live_head: u64,
    first_available: Option<u64>,
) -> Option<RecoveryPlan> {
    let added = added_accounts(next, subscribed);
    if added.is_empty() {
        return None;
    }
    Some(RecoveryPlan {
        accounts: added,
        from_slot: recovery_from_slot(captured_live_head, first_available),
        until_slot: captured_live_head,
    })
}

pub fn live_account_resub(next: &[String], subscribed: &[String]) -> Option<Vec<String>> {
    if next == subscribed {
        None
    } else {
        Some(next.to_vec())
    }
}

/// Slots to rewind on account-set resub (~13s). Covers next-slot leftover unwrap.
pub const RESUB_REWIND_SLOTS: u64 = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSetResub {
    pub accounts: Vec<String>,
    pub from_slot: Option<u64>,
    pub live_tip: Option<u64>,
    pub catchup: bool,
}

pub fn resub_from_slot(last_slot: Option<u64>, first_available: Option<u64>) -> Option<u64> {
    let tip = last_slot?;
    let rewind = tip.saturating_sub(RESUB_REWIND_SLOTS);
    Some(match first_available {
        Some(first) if rewind < first => first,
        _ => rewind,
    })
}

/// Dead for primary: live resub is `live_account_resub` + `primary_subscribe_request`.
/// Call sites were removed in Task 6. Recovery rewind is a sidecar
/// (`recovery_plan_after_account_growth`), not primary catchup.
pub fn account_set_resub_plan(
    next: &[String],
    subscribed: &[String],
    last_slot: Option<u64>,
    first_available: Option<u64>,
) -> Option<AccountSetResub> {
    if next == subscribed {
        return None;
    }
    let from_slot = resub_from_slot(last_slot, first_available);
    Some(AccountSetResub {
        accounts: next.to_vec(),
        from_slot,
        live_tip: last_slot,
        catchup: from_slot.is_some(),
    })
}

fn tx_include_filter(account_include: Vec<String>) -> SubscribeRequestFilterTransactions {
    SubscribeRequestFilterTransactions {
        vote: Some(false),
        failed: Some(false),
        account_include,
        ..Default::default()
    }
}

/// Recovery sidecar request: bounded `from_slot`. Primary never uses this.
pub fn recovery_subscribe_request(plan: &RecoveryPlan) -> SubscribeRequest {
    subscribe_request(&plan.accounts, Some(plan.from_slot))
}

pub fn subscribe_ping_reply_id(ping_id: Option<i32>) -> i32 {
    ping_id.unwrap_or(1)
}

pub fn live_resub_and_growth(
    next: &[String],
    subscribed: &[String],
    captured_live_head: Option<u64>,
    first_available: Option<u64>,
) -> Option<(Vec<String>, Option<RecoveryPlan>)> {
    let next = live_account_resub(next, subscribed)?;
    let growth = captured_live_head.and_then(|head| {
        recovery_plan_after_account_growth(subscribed, &next, head, first_available)
    });
    Some((next, growth))
}

pub fn drop_tape_reason(kind: QueueKind) -> &'static str {
    match kind {
        QueueKind::Priority => "drop_priority",
        QueueKind::Normal => "drop_normal",
    }
}

pub fn should_replace_primary_on_queue_drop(source: FeedSource) -> bool {
    matches!(source, FeedSource::Live)
}

/// Exit only after the stream has moved past the captured head. A heartbeat
/// or tx at `until_slot` stays open so remaining txs in that slot still enqueue.
pub fn recovery_should_exit(observed_slot: u64, until_slot: u64) -> bool {
    observed_slot > until_slot
}

fn take_one_unary_sample(rx: &mut mpsc::Receiver<u64>) -> Option<u64> {
    rx.try_recv().ok()
}

pub fn replace_sidecar(
    slot: &mut Option<tokio::task::JoinHandle<()>>,
    next: tokio::task::JoinHandle<()>,
) {
    if let Some(prev) = slot.take() {
        prev.abort();
    }
    *slot = Some(next);
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Monotonic live-head checkpoint. Persist via `take_dirty()`, never per-slot SQLite.
struct SlotCheckpoint {
    max: AtomicU64,
    dirty: AtomicBool,
}

impl SlotCheckpoint {
    fn new(initial: u64) -> Self {
        Self {
            max: AtomicU64::new(initial),
            dirty: AtomicBool::new(false),
        }
    }

    fn observe(&self, slot: u64) -> u64 {
        let mut cur = self.max.load(Ordering::Relaxed);
        while slot > cur {
            match self
                .max
                .compare_exchange_weak(cur, slot, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => {
                    self.dirty.store(true, Ordering::Release);
                    return slot;
                }
                Err(actual) => cur = actual,
            }
        }
        cur
    }

    fn take_dirty(&self) -> Option<u64> {
        if self.dirty.swap(false, Ordering::AcqRel) {
            Some(self.max.load(Ordering::Acquire))
        } else {
            None
        }
    }

    fn restore_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
    }
}

async fn flush_slot_checkpoint(store: &Store, ck: &SlotCheckpoint) {
    if let Some(slot) = ck.take_dirty() {
        if store.save_last_ys_slot(slot).await.is_err() {
            ck.restore_dirty();
        }
    }
}

fn health_lock(health: &StdMutex<FeedHealth>) -> std::sync::MutexGuard<'_, FeedHealth> {
    health.lock().unwrap_or_else(|e| e.into_inner())
}

fn note_stream_activity(health: &StdMutex<FeedHealth>, now: Instant) {
    let mut h = health_lock(health);
    h.last_activity = Some(match h.last_activity {
        Some(prev) => note_activity(prev, now),
        None => now,
    });
    h.last_activity_unix = Some(unix_secs_now());
}

fn observe_live_slot(health: &StdMutex<FeedHealth>, slot: u64, now: Instant) -> u64 {
    let mut h = health_lock(health);
    h.last_activity = Some(now);
    h.last_activity_unix = Some(unix_secs_now());
    let head = match h.live_head_slot {
        Some(cur) => advance_live_head(cur, slot),
        None => slot,
    };
    h.live_head_slot = Some(head);
    head
}

fn sync_queue_stats(queues: &IngressQueues, health: &StdMutex<FeedHealth>) {
    let mut h = health_lock(health);
    let (priority, normal) = queues.depths();
    h.priority_depth = priority;
    h.normal_depth = normal;
    h.priority_drops = queues.stats.priority_drops.load(Ordering::Relaxed);
    h.normal_drops = queues.stats.normal_drops.load(Ordering::Relaxed);
}

fn freshness_for_envelope(health: &StdMutex<FeedHealth>, env: &TxEnvelope) -> bool {
    let mut h = health_lock(health);
    match env.source {
        FeedSource::Live => {
            let head = match h.live_head_slot {
                Some(cur) => advance_live_head(cur, env.slot),
                None => env.slot,
            };
            h.live_head_slot = Some(head);
            if env.filters.iter().any(|f| f == "packs") {
                h.last_target_signature = Some(env.signature.clone());
                h.last_target_slot = Some(env.slot);
            }
            is_fresh(head, env.slot)
        }
        FeedSource::Recovery => {
            h.recovery_current = Some(env.slot);
            match h.live_head_slot {
                Some(head) => is_fresh(head, env.slot),
                None => false,
            }
        }
    }
}

fn update_slot(update: &SubscribeUpdate) -> Option<u64> {
    match &update.update_oneof {
        Some(UpdateOneof::Slot(slot)) => Some(slot.slot),
        Some(UpdateOneof::Transaction(tx)) => Some(tx.slot),
        _ => None,
    }
}

fn tx_envelope(update: &SubscribeUpdate, source: FeedSource) -> Option<TxEnvelope> {
    let json = update_to_tx_json(update)?;
    let signature = tx_sig_b58(update)?;
    let slot = match &update.update_oneof {
        Some(UpdateOneof::Transaction(tx)) => tx.slot,
        _ => return None,
    };
    Some(TxEnvelope {
        signature,
        slot,
        source,
        received: Instant::now(),
        filters: update.filters.clone(),
        json,
    })
}

/// Runtime-only: opens a Yellowstone socket. Lib tests must not call this.
pub async fn run_yellowstone_forever(
    endpoint: String,
    x_token: Option<String>,
    follow: Arc<Mutex<FollowState>>,
    knobs: HopKnobs,
    store: Store,
    rt: RuntimeState,
    exec: Arc<dyn SwapExec>,
    pools: PoolCache,
    feed_health: Arc<StdMutex<FeedHealth>>,
) {
    let mut backoff = BACKOFF_MIN;
    let seen_sigs = Arc::new(StdMutex::new(SeenSignatures::new(SEEN_SIG_CAP)));
    let mut sidecar: Option<tokio::task::JoinHandle<()>> = None;
    let mut captured_live_head: Option<u64> = None;
    let (queues, worker) = IngressQueues::new();
    tokio::spawn(run_ingress_worker(
        worker,
        Arc::clone(&seen_sigs),
        Arc::clone(&feed_health),
        Arc::clone(&follow),
        knobs.clone(),
        store.clone(),
        rt.clone(),
        Arc::clone(&exec),
        pools.clone(),
    ));
    loop {
        match run_yellowstone_once(
            &endpoint,
            x_token.as_deref(),
            &follow,
            &store,
            queues.clone(),
            Arc::clone(&feed_health),
            &mut sidecar,
            captured_live_head,
            &mut backoff,
        )
        .await
        {
            Ok(()) => {
                tracing::warn!("yellowstone stream ended; reconnecting");
            }
            Err(error) => {
                // `{:#}` walks the cause chain. `to_string()` prints only the
                // outermost context, which reduces every connect failure to the
                // bare label "yellowstone connect" and hides why it failed.
                let error = crate::redact_error_urls(&format!("{error:#}"));
                tracing::warn!(error = %error, "yellowstone dropped; reconnecting");
            }
        }
        captured_live_head = health_lock(&feed_health)
            .live_head_slot
            .or(captured_live_head);
        {
            let mut h = health_lock(&feed_health);
            h.status = FeedStatus::Degraded;
            h.reconnects = h.reconnects.saturating_add(1);
        }
        let _kept = {
            let guard = follow.lock().await;
            keep_follow_on_drop(&guard)
        };
        tokio::time::sleep(backoff).await;
        backoff = next_backoff(backoff);
    }
}

async fn run_yellowstone_once(
    endpoint: &str,
    x_token: Option<&str>,
    follow: &Arc<Mutex<FollowState>>,
    store: &Store,
    queues: IngressQueues,
    health: Arc<StdMutex<FeedHealth>>,
    sidecar: &mut Option<tokio::task::JoinHandle<()>>,
    captured_live_head: Option<u64>,
    backoff: &mut Duration,
) -> Result<()> {
    let mut client = connect_geyser(endpoint, x_token).await?;
    let crash_seed = if captured_live_head.is_none() {
        store.load_last_ys_slot().await.ok().flatten()
    } else {
        None
    };
    let mut first_available = None;
    if let Ok(info) = client.subscribe_replay_info().await {
        first_available = info.first_available;
        if let (Some(saved), Some(first)) = (crash_seed.or(captured_live_head), first_available) {
            if saved < first {
                let row = yellowstone_gap_tape(saved, first, Duration::ZERO);
                let _ = store.insert_tape(&row.kind, &row.reason, None).await;
            }
        }
    }

    let accounts = initial_subscribe_accounts(follow, store).await;
    let (mut sink, mut stream) = client
        .subscribe_with_request(Some(primary_subscribe_request(&accounts)))
        .await
        .context("yellowstone subscribe")?;
    *backoff = BACKOFF_MIN;
    let mut subscribed = accounts;
    {
        let mut h = health_lock(&health);
        h.status = FeedStatus::Live;
        h.last_activity = Some(Instant::now());
        h.last_activity_unix = Some(unix_secs_now());
    }

    // Deferred until the primary reports a slot: the hole ends where this
    // stream resumes, which is not known until it delivers.
    let mut pending_recovery_head: Option<u64> = captured_live_head.or(crash_seed);

    let (endpoint_tx, mut endpoint_rx) = mpsc::channel::<u64>(1);
    let _unary_guard = AbortOnDrop(tokio::spawn(run_unary_lag_task(
        endpoint.to_owned(),
        x_token.map(str::to_owned),
        endpoint_tx,
    )));

    let mut last_activity = Instant::now();
    let mut last_slot: Option<u64> = None;
    let mut lag_streak: u32 = 0;
    let mut stall_tick = tokio::time::interval(Duration::from_secs(1));
    stall_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ping_tick = tokio::time::interval(CLIENT_PING_EVERY);
    ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let ck = SlotCheckpoint::new(crash_seed.or(captured_live_head).unwrap_or(0));

    let result: Result<()> = async {
        loop {
            tokio::select! {
                msg = stream.next() => {
                    let Some(msg) = msg else {
                        return Ok(());
                    };
                    let update = msg.context("yellowstone message")?;
                    if let (Some(resume), Some(head)) =
                        (update_slot(&update), pending_recovery_head)
                    {
                        pending_recovery_head = None;
                        if let Some(plan) = recovery_plan_after_reconnect(
                            &subscribed,
                            head,
                            resume,
                            first_available,
                        ) {
                            spawn_recovery_sidecar(
                                sidecar,
                                endpoint.to_owned(),
                                x_token.map(str::to_owned),
                                plan,
                                queues.clone(),
                                Arc::clone(&health),
                                store.clone(),
                            );
                        }
                    }
                    match &update.update_oneof {
                        Some(UpdateOneof::Ping(ping)) => {
                            let now = Instant::now();
                            last_activity = now;
                            note_stream_activity(&health, now);
                            // SubscribeUpdatePing carries no id in yellowstone-grpc-proto 9.1.
                            let _ = ping;
                            let id = subscribe_ping_reply_id(None);
                            let _ = sink
                                .send(SubscribeRequest {
                                    ping: Some(SubscribeRequestPing { id }),
                                    ..Default::default()
                                })
                                .await;
                        }
                        Some(UpdateOneof::Pong(_)) => {
                            let now = Instant::now();
                            last_activity = now;
                            note_stream_activity(&health, now);
                        }
                        Some(UpdateOneof::Slot(slot)) => {
                            let now = Instant::now();
                            last_activity = now;
                            last_slot = Some(slot.slot);
                            observe_live_slot(&health, slot.slot, now);
                            ck.observe(slot.slot);
                            if let Some(next) = current_subscribe_accounts(follow, store).await {
                                let head = health_lock(&health).live_head_slot;
                                if let Some((next_accounts, growth)) =
                                    live_resub_and_growth(&next, &subscribed, head, first_available)
                                {
                                    sink.send(primary_subscribe_request(&next_accounts))
                                        .await
                                        .context("resubscribe")?;
                                    if let Some(plan) = growth {
                                        spawn_recovery_sidecar(
                                            sidecar,
                                            endpoint.to_owned(),
                                            x_token.map(str::to_owned),
                                            plan,
                                            queues.clone(),
                                            Arc::clone(&health),
                                            store.clone(),
                                        );
                                    }
                                    subscribed = next_accounts;
                                    tracing::info!(
                                        accounts = subscribed.len(),
                                        "yellowstone resubscribed"
                                    );
                                }
                            }
                        }
                        Some(UpdateOneof::Transaction(_)) => {
                            let now = Instant::now();
                            last_activity = now;
                            if let Some(slot) = update_slot(&update) {
                                observe_live_slot(&health, slot, now);
                                ck.observe(slot);
                            }
                            if let Some(env) = tx_envelope(&update, FeedSource::Live) {
                                enqueue_or_fault(&queues, env, store, &health).await?;
                            }
                        }
                        _ => {}
                    }
                }
                _ = stall_tick.tick() => {
                    flush_slot_checkpoint(store, &ck).await;
                    let now = Instant::now();
                    if stall_after(last_activity, now, STREAM_STALL) {
                        let duration = now.saturating_duration_since(last_activity);
                        let live_head = health_lock(&health).live_head_slot;
                        let (from, to) = stall_gap_slots(last_slot, live_head);
                        let row = yellowstone_gap_tape(from, to, duration);
                        let _ = store.insert_tape(&row.kind, &row.reason, None).await;
                        anyhow::bail!("yellowstone stall");
                    }
                    sync_queue_stats(&queues, &health);
                    if let Some(next) = current_subscribe_accounts(follow, store).await {
                        let head = health_lock(&health).live_head_slot;
                        if let Some((next_accounts, growth)) =
                            live_resub_and_growth(&next, &subscribed, head, first_available)
                        {
                            sink.send(primary_subscribe_request(&next_accounts))
                                .await
                                .context("resubscribe")?;
                            if let Some(plan) = growth {
                                spawn_recovery_sidecar(
                                    sidecar,
                                    endpoint.to_owned(),
                                    x_token.map(str::to_owned),
                                    plan,
                                    queues.clone(),
                                    Arc::clone(&health),
                                    store.clone(),
                                );
                            }
                            subscribed = next_accounts;
                            tracing::info!(
                                accounts = subscribed.len(),
                                "yellowstone resubscribed"
                            );
                        }
                    }
                }
                _ = ping_tick.tick() => {
                    let _ = sink
                        .send(SubscribeRequest {
                            ping: Some(SubscribeRequestPing { id: 1 }),
                            ..Default::default()
                        })
                        .await;
                }
            }
            if let Some(endpoint_head) = take_one_unary_sample(&mut endpoint_rx) {
                if apply_unary_lag_sample(&health, &mut lag_streak, endpoint_head) {
                    health_lock(&health).status = FeedStatus::Degraded;
                    let _ = store.insert_tape("yellowstone", "lag_replace", None).await;
                    anyhow::bail!("yellowstone lag_replace");
                }
            }
        }
    }
    .await;
    flush_slot_checkpoint(store, &ck).await;
    result
}

async fn enqueue_or_fault(
    queues: &IngressQueues,
    env: TxEnvelope,
    store: &Store,
    health: &StdMutex<FeedHealth>,
) -> Result<()> {
    let source = env.source;
    match queues.try_enqueue(env) {
        Ok(_) => {
            sync_queue_stats(queues, health);
            Ok(())
        }
        Err(kind) => {
            let reason = drop_tape_reason(kind);
            let _ = store.insert_tape("yellowstone", reason, None).await;
            health_lock(health).status = FeedStatus::Degraded;
            sync_queue_stats(queues, health);
            if should_replace_primary_on_queue_drop(source) {
                anyhow::bail!("yellowstone {reason}");
            }
            Ok(())
        }
    }
}

fn apply_unary_lag_sample(
    health: &StdMutex<FeedHealth>,
    lag_streak: &mut u32,
    endpoint_head: u64,
) -> bool {
    let live_head = health_lock(health).live_head_slot;
    {
        let mut h = health_lock(health);
        h.endpoint_head_slot = Some(endpoint_head);
        if let Some(live) = live_head {
            h.lag_slots = Some(slot_lag_vs_endpoint(live, endpoint_head));
        }
    }
    let Some(live) = live_head else {
        return false;
    };
    let lag = slot_lag_vs_endpoint(live, endpoint_head);
    *lag_streak = lag_streak_after(*lag_streak, lag);
    should_replace_for_lag(*lag_streak)
}

async fn run_unary_lag_task(
    endpoint: String,
    x_token: Option<String>,
    endpoint_tx: mpsc::Sender<u64>,
) {
    let mut unary = None;
    let mut tick = tokio::time::interval(UNARY_SLOT_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if unary.is_none() {
            match connect_geyser(&endpoint, x_token.as_deref()).await {
                Ok(client) => unary = Some(client),
                Err(error) => {
                    let error = crate::redact_error_urls(&error.to_string());
                    tracing::warn!(error = %error, "yellowstone unary connect");
                    continue;
                }
            }
        }
        let Some(client) = unary.as_mut() else {
            continue;
        };
        match client.get_slot(Some(CommitmentLevel::Processed)).await {
            Ok(r) => match endpoint_tx.try_send(r.slot) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => break,
                Err(mpsc::error::TrySendError::Full(_)) => {}
            },
            Err(error) => {
                tracing::warn!(
                    error = %crate::url_free_error(error),
                    "yellowstone unary get_slot"
                );
                unary = None;
            }
        }
    }
}

fn spawn_recovery_sidecar(
    sidecar: &mut Option<tokio::task::JoinHandle<()>>,
    endpoint: String,
    x_token: Option<String>,
    plan: RecoveryPlan,
    queues: IngressQueues,
    health: Arc<StdMutex<FeedHealth>>,
    store: Store,
) {
    if plan.from_slot >= plan.until_slot {
        return;
    }
    {
        let mut h = health_lock(&health);
        h.recovery_active = true;
        h.recovery_from = Some(plan.from_slot);
        h.recovery_to = Some(plan.until_slot);
        h.recovery_current = Some(plan.from_slot);
    }
    let handle = tokio::spawn(async move {
        run_recovery_sidecar(&endpoint, x_token.as_deref(), plan, queues, health, store).await;
    });
    replace_sidecar(sidecar, handle);
}

async fn run_recovery_sidecar(
    endpoint: &str,
    x_token: Option<&str>,
    plan: RecoveryPlan,
    queues: IngressQueues,
    health: Arc<StdMutex<FeedHealth>>,
    store: Store,
) {
    let result = recovery_sidecar_inner(endpoint, x_token, &plan, &queues, &health, &store).await;
    if let Err(error) = result {
        let error = crate::redact_error_urls(&format!("{error:#}"));
        tracing::warn!(error = %error, "yellowstone recovery sidecar ended");
    }
    health_lock(&health).recovery_active = false;
}

async fn recovery_sidecar_inner(
    endpoint: &str,
    x_token: Option<&str>,
    plan: &RecoveryPlan,
    queues: &IngressQueues,
    health: &StdMutex<FeedHealth>,
    store: &Store,
) -> Result<()> {
    let mut client = connect_geyser(endpoint, x_token).await?;
    let (mut sink, mut stream) = client
        .subscribe_with_request(Some(recovery_subscribe_request(plan)))
        .await
        .context("recovery subscribe")?;
    let mut last_slot = None;
    while let Some(msg) = stream.next().await {
        let update = msg.context("recovery message")?;
        if matches!(&update.update_oneof, Some(UpdateOneof::Ping(_))) {
            let id = subscribe_ping_reply_id(None);
            let _ = sink
                .send(SubscribeRequest {
                    ping: Some(SubscribeRequestPing { id }),
                    ..Default::default()
                })
                .await;
            continue;
        }
        let slot = update_slot(&update);
        if let Some(env) = tx_envelope(&update, FeedSource::Recovery) {
            enqueue_or_fault(queues, env, store, health).await?;
        }
        if let Some(slot) = slot {
            last_slot = Some(slot);
            health_lock(health).recovery_current = Some(slot);
            if recovery_should_exit(slot, plan.until_slot) {
                return Ok(());
            }
        }
    }
    if last_slot.map(|s| s < plan.until_slot).unwrap_or(true) {
        let _ = store
            .insert_tape("yellowstone", "recovery_incomplete", None)
            .await;
    }
    Ok(())
}

async fn run_ingress_worker(
    mut worker: IngressWorker,
    seen_sigs: Arc<StdMutex<SeenSignatures>>,
    health: Arc<StdMutex<FeedHealth>>,
    follow: Arc<Mutex<FollowState>>,
    knobs: HopKnobs,
    store: Store,
    rt: RuntimeState,
    exec: Arc<dyn SwapExec>,
    pools: PoolCache,
) {
    while let Some(env) = worker.recv().await {
        {
            let mut seen = seen_sigs.lock().unwrap_or_else(|e| e.into_inner());
            if !seen.admit(&env.signature) {
                continue;
            }
        }
        let fresh = freshness_for_envelope(&health, &env);
        dispatch_tx_json(
            env.json,
            fresh,
            &follow,
            &knobs,
            &store,
            &rt,
            Arc::clone(&exec),
            &pools,
        )
        .await;
    }
}

async fn connect_geyser(
    endpoint: &str,
    x_token: Option<&str>,
) -> Result<GeyserGrpcClient<impl yellowstone_grpc_client::Interceptor>> {
    let mut builder =
        GeyserGrpcClient::build_from_shared(endpoint.to_owned()).context("yellowstone endpoint")?;
    if let Some(token) = x_token.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.x_token(Some(token.to_owned())).context("x-token")?;
    }
    if endpoint.starts_with("https://") {
        builder = builder
            .tls_config(ClientTlsConfig::new().with_native_roots())
            .context("yellowstone tls")?;
    }
    builder
        .connect()
        .await
        .map_err(crate::url_free_error)
        .context("yellowstone connect")
}

/// `None` on a roster read failure. Substituting an empty pack set here would
/// make the account set differ from `subscribed` and drive a resub that strips
/// every pack wallet off the live filter — fail-open on the accounts baton
/// exists to watch. Callers must skip the resub check instead.
async fn current_subscribe_accounts(
    follow: &Arc<Mutex<FollowState>>,
    store: &Store,
) -> Option<Vec<String>> {
    let pack_keys = pack_wallet_keys(&store.load_roster().await.ok()?);
    let guard = follow.lock().await;
    Some(subscribe_accounts(&guard, &pack_keys))
}

/// Connect-time set. There is nothing subscribed yet to fall back to, so a
/// roster read failure falls back to the seeded roster rather than opening a
/// stream with no pack wallets in it.
async fn initial_subscribe_accounts(
    follow: &Arc<Mutex<FollowState>>,
    store: &Store,
) -> Vec<String> {
    let roster = store
        .load_roster()
        .await
        .unwrap_or_else(|_| PackRoster::seeded());
    let pack_keys = pack_wallet_keys(&roster);
    let guard = follow.lock().await;
    subscribe_accounts(&guard, &pack_keys)
}

/// Buy / flatten / any send must not await on the Geyser subscribe task.
pub fn should_offload_exec(decoded: &Decoded) -> bool {
    matches!(
        decoded,
        Decoded::Pool(PoolOp::CreatePool { .. } | PoolOp::Withdraw { .. })
            | Decoded::PackFirstBuy { .. }
    )
}

async fn dispatch_tx_json(
    json: Value,
    fresh: bool,
    follow: &Arc<Mutex<FollowState>>,
    knobs: &HopKnobs,
    store: &Store,
    rt: &RuntimeState,
    exec: Arc<dyn SwapExec>,
    pools: &PoolCache,
) {
    let roster = store
        .load_roster()
        .await
        .unwrap_or_else(|_| PackRoster::seeded());
    let mut deployers = Vec::new();
    if let Ok(armed) = store.load_armed().await {
        deployers.extend(armed.into_iter().map(|a| a.launcher));
    }
    if let Ok(cands) = store.load_candidates().await {
        deployers.extend(cands.into_iter().filter_map(|c| c.dev));
    }
    for decoded in decode_tx_with(&json, &roster, &deployers) {
        if let Decoded::Pool(PoolOp::CreatePool { mint, pool }) = &decoded {
            pools.remember(*mint, *pool);
        }
        if should_offload_exec(&decoded) {
            let store = store.clone();
            let rt = rt.clone();
            let exec = Arc::clone(&exec);
            let knobs = knobs.clone();
            tokio::spawn(async move {
                let mut follow = FollowState {
                    hot: Vec::new(),
                    pin: rt.snapshot().pin,
                };
                if let Err(error) = on_decoded(
                    decoded,
                    &mut follow,
                    &knobs,
                    &store,
                    &rt,
                    exec.as_ref(),
                    fresh,
                )
                .await
                {
                    let error = crate::redact_error_urls(&error.to_string());
                    tracing::warn!(error = %error, "on_decoded failed");
                }
            });
            continue;
        }
        let mut guard = follow.lock().await;
        apply_pin(&mut guard, rt.snapshot().pin, unix_now());
        if let Err(error) =
            on_decoded(decoded, &mut guard, knobs, store, rt, exec.as_ref(), fresh).await
        {
            let error = crate::redact_error_urls(&error.to_string());
            tracing::warn!(error = %error, "on_decoded failed");
        }
    }
}

fn update_to_tx_json(update: &SubscribeUpdate) -> Option<Value> {
    let tx = match &update.update_oneof {
        Some(UpdateOneof::Transaction(t)) => t.transaction.as_ref()?,
        _ => return None,
    };
    Some(tx_info_to_json(tx, unix_now()))
}

fn tx_sig_b58(update: &SubscribeUpdate) -> Option<String> {
    let info = match &update.update_oneof {
        Some(UpdateOneof::Transaction(t)) => t.transaction.as_ref()?,
        _ => return None,
    };
    if info.signature.is_empty() {
        return None;
    }
    Some(bs58_key(&info.signature))
}

fn tx_info_to_json(info: &SubscribeUpdateTransactionInfo, fallback_now: i64) -> Value {
    let meta = info.meta.as_ref();
    let message = info.transaction.as_ref().and_then(|t| t.message.as_ref());
    let mut keys = Vec::new();
    if let Some(msg) = message {
        for k in &msg.account_keys {
            keys.push(bs58_key(k));
        }
    }
    let instructions = message
        .map(|m| {
            m.instructions
                .iter()
                .map(compiled_ix_json)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let inner = meta
        .map(|m| {
            m.inner_instructions
                .iter()
                .map(|g| {
                    json!({
                        "index": g.index,
                        "instructions": g.instructions.iter().map(|inner| {
                            json!({
                                "programIdIndex": inner.program_id_index,
                                "accounts": inner.accounts.clone(),
                                "data": inner.data.clone()
                            })
                        }).collect::<Vec<_>>()
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let pre = meta.map(|m| m.pre_balances.clone()).unwrap_or_default();
    let post = meta.map(|m| m.post_balances.clone()).unwrap_or_default();
    let pre_tb = meta
        .map(|m| {
            m.pre_token_balances
                .iter()
                .map(token_bal_json)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let post_tb = meta
        .map(|m| {
            m.post_token_balances
                .iter()
                .map(token_bal_json)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let loaded_w = meta
        .map(|m| {
            m.loaded_writable_addresses
                .iter()
                .map(|k| json!(bs58_key(k)))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let loaded_r = meta
        .map(|m| {
            m.loaded_readonly_addresses
                .iter()
                .map(|k| json!(bs58_key(k)))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({
        "transaction": {
            "message": {
                "accountKeys": keys,
                "instructions": instructions
            }
        },
        "meta": {
            "preBalances": pre,
            "postBalances": post,
            "preTokenBalances": pre_tb,
            "postTokenBalances": post_tb,
            "innerInstructions": inner,
            "loadedAddresses": {
                "writable": loaded_w,
                "readonly": loaded_r
            }
        },
        "blockTime": fallback_now
    })
}

fn compiled_ix_json(ix: &yellowstone_grpc_proto::prelude::CompiledInstruction) -> Value {
    json!({
        "programIdIndex": ix.program_id_index,
        "accounts": ix.accounts.iter().copied().collect::<Vec<u8>>(),
        "data": ix.data.iter().copied().collect::<Vec<u8>>()
    })
}

fn token_bal_json(tb: &yellowstone_grpc_proto::prelude::TokenBalance) -> Value {
    let ui = tb.ui_token_amount.as_ref();
    json!({
        "accountIndex": tb.account_index,
        "mint": tb.mint,
        "owner": tb.owner,
        "programId": tb.program_id,
        "uiTokenAmount": {
            "amount": ui.map(|u| u.amount.as_str()).unwrap_or("0"),
            "decimals": ui.map(|u| u.decimals).unwrap_or(0)
        }
    })
}

fn bs58_key(bytes: &[u8]) -> String {
    if let Ok(pk) = Pubkey::try_from(bytes) {
        return pk.to_string();
    }
    solana_sdk::bs58::encode(bytes).into_string()
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::PUMPSWAP;
    use crate::follow::seed_launcher;
    use crate::store::Store;

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn temp_store() -> (tempfile::NamedTempFile, String) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", file.path().display());
        (file, url)
    }

    fn empty_follow() -> FollowState {
        FollowState {
            hot: Vec::new(),
            pin: None,
        }
    }

    fn roster_pack_keys(roster: &crate::detect::PackRoster) -> Vec<String> {
        let mut keys = Vec::new();
        for pack in roster.packs.iter().filter(|p| p.enabled) {
            for pair in &pack.opener_pairs {
                keys.push(pair.a.to_string());
                keys.push(pair.b.to_string());
            }
            for grind in &pack.grind_wallets {
                keys.push(grind.to_string());
            }
        }
        keys
    }

    fn all_included(req: &SubscribeRequest) -> Vec<String> {
        req.transactions
            .values()
            .flat_map(|f| f.account_include.iter().cloned())
            .collect()
    }

    #[test]
    fn subscribe_accounts_are_hot_plus_dbc_not_pumpswap() {
        let follow = seed_launcher(pk(1), 0);
        let acc = subscribe_accounts(&follow, &[]);
        assert!(acc.contains(&DBC.to_owned()), "{acc:?}");
        assert!(
            !acc.contains(&PUMPSWAP.to_owned()),
            "idle include must not contain PumpSwap: {acc:?}"
        );
        assert!(acc.contains(&pk(1).to_string()), "{acc:?}");
        assert_eq!(acc.len(), 2);
    }

    #[test]
    fn subscribe_accounts_change_when_hot_set_changes() {
        let mut follow = seed_launcher(pk(1), 0);
        let before = subscribe_accounts(&follow, &[]);
        follow.hot.push(crate::follow::HotWallet {
            pubkey: pk(2),
            role: crate::follow::HotRole::Pending,
            hop_amount_lamports: Some(1),
            started_at_unix: 1,
        });
        let after = subscribe_accounts(&follow, &[]);
        assert_ne!(before, after);
        assert!(after.contains(&pk(2).to_string()));
        assert!(!after.contains(&PUMPSWAP.to_owned()));
    }

    #[test]
    fn empty_hot_set_still_watches_dbc_not_pumpswap() {
        let acc = subscribe_accounts(&empty_follow(), &[]);
        assert_eq!(acc, vec![DBC.to_owned()]);
        assert!(!acc.contains(&PUMPSWAP.to_owned()));
    }

    #[test]
    fn subscribe_accounts_merge_pack_wallets_and_exclude_pumpswap() {
        let follow = seed_launcher(pk(1), 0);
        let keys = roster_pack_keys(&crate::detect::PackRoster::seeded());
        assert!(!keys.is_empty());
        let acc = subscribe_accounts(&follow, &keys);
        assert!(acc.contains(&DBC.to_owned()), "{acc:?}");
        assert!(acc.contains(&pk(1).to_string()), "{acc:?}");
        for k in &keys {
            assert!(acc.contains(k), "missing pack wallet {k} in {acc:?}");
        }
        assert!(!acc.contains(&PUMPSWAP.to_owned()), "{acc:?}");
    }

    #[test]
    fn subscribe_accounts_cap_pack_wallets_at_32() {
        let pack: Vec<String> = (10u8..50).map(|n| pk(n).to_string()).collect();
        assert_eq!(pack.len(), 40);
        let acc = subscribe_accounts(&empty_follow(), &pack);
        assert_eq!(acc[0], DBC);
        assert_eq!(acc.len(), 1 + 32);
        assert!(!acc.contains(&PUMPSWAP.to_owned()));
    }

    #[test]
    fn subscribe_request_includes_slots_filter() {
        let req = subscribe_request(&[DBC.to_owned()], None);
        assert!(
            !req.slots.is_empty(),
            "slots heartbeat filter must be present: {req:?}"
        );
    }

    #[test]
    fn subscribe_request_sets_from_slot_when_some() {
        let req = subscribe_request(&[DBC.to_owned()], Some(7_001));
        assert_eq!(req.from_slot, Some(7_001));
    }

    #[test]
    fn subscribe_request_from_slot_none_when_absent() {
        let req = subscribe_request(&[DBC.to_owned()], None);
        assert_eq!(req.from_slot, None);
    }

    #[test]
    fn primary_subscribe_request_never_sets_from_slot() {
        let req = primary_subscribe_request(&[DBC.to_owned()]);
        assert_eq!(req.from_slot, None);
        let req = primary_subscribe_request(&[DBC.to_owned(), pk(1).to_string()]);
        assert_eq!(req.from_slot, None);
    }

    #[test]
    fn checkpoint_2000_behind_still_primary_from_slot_none() {
        let persisted = Some(441_297_828u64);
        let live = 441_300_073u64;
        assert!(live - persisted.unwrap() > 2_000);
        let req = primary_subscribe_request(&[DBC.to_owned()]);
        assert_eq!(
            req.from_slot, None,
            "persisted slot must not set primary from_slot"
        );
    }

    #[test]
    fn recovery_plan_after_reconnect_clamps_32_and_cannot_mark_primary_catchup() {
        let accounts = vec![DBC.to_owned(), pk(1).to_string()];
        let plan = recovery_plan_after_reconnect(&accounts, 1_000, 1_112, None).expect("plan");
        assert_eq!(plan.from_slot, 1_000 - RECOVERY_REWIND_SLOTS);
        assert_eq!(plan.until_slot, 1_112);
        assert_eq!(plan.accounts, accounts);
        let primary = primary_subscribe_request(&accounts);
        assert_eq!(primary.from_slot, None);
    }

    #[test]
    fn recovery_window_spans_the_outage_not_the_slots_before_it() {
        // 45s of failed connects (~112 slots) is the hole. Replaying [head-32, head]
        // re-fetches slots we already had and never fetches the ones we missed.
        let head = 441_452_235u64;
        let resume = head + 112;
        let plan = recovery_plan_after_reconnect(&[DBC.to_owned()], head, resume, None).expect("p");
        assert_eq!(plan.until_slot, resume, "must forward-fill to the resume slot");
        assert_ne!(
            plan.until_slot, head,
            "until_slot must not be the pre-drop head"
        );
        for missed in [head + 1, head + 56, resume] {
            assert!(
                missed > plan.from_slot && missed <= plan.until_slot,
                "slot {missed} lost in the outage must be inside the recovery window"
            );
        }
        assert!(
            !recovery_should_exit(head + 56, plan.until_slot),
            "sidecar must stay open across the whole hole"
        );
        assert!(recovery_should_exit(resume + 1, plan.until_slot));
    }

    #[test]
    fn recovery_window_is_capped_so_a_stale_checkpoint_cannot_replay_hours() {
        // Observed on the box: persisted checkpoint 441309932 while the tip was
        // 441402917 — ~93k slots (10h) behind.
        let stale = 441_309_932u64;
        let resume = 441_402_917u64;
        let plan = recovery_plan_after_reconnect(&[DBC.to_owned()], stale, resume, None).expect("p");
        assert_eq!(plan.from_slot, resume - MAX_RECOVERY_SPAN_SLOTS);
        assert_eq!(plan.until_slot, resume);
        assert!(plan.until_slot - plan.from_slot <= MAX_RECOVERY_SPAN_SLOTS);
    }

    #[test]
    fn recovery_plan_clamps_to_first_available_and_is_none_without_a_hole() {
        let plan = recovery_plan_after_reconnect(&[DBC.to_owned()], 1_000, 1_010, Some(990))
            .expect("plan");
        assert_eq!(plan.from_slot, 990, "must not request below the replay buffer");
        assert!(
            recovery_plan_after_reconnect(&[DBC.to_owned()], 1_000, 968, None).is_none(),
            "resume at or behind the rewind leaves no hole to fill"
        );
        assert!(
            recovery_plan_after_reconnect(&[DBC.to_owned()], 1_000, 1_000, Some(1_000)).is_none(),
            "same-slot resume is not a hole"
        );
    }

    #[test]
    fn roster_read_failure_must_not_strip_pack_wallets_from_the_live_filter() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let current = prod
            .split("async fn current_subscribe_accounts")
            .nth(1)
            .expect("current_subscribe_accounts")
            .split("async fn initial_subscribe_accounts")
            .next()
            .expect("body");
        assert!(
            !current.contains("Err(_) => Vec::new()"),
            "an empty pack set drives a resub that removes every pack wallet"
        );
        assert!(
            current.contains("Option<Vec<String>>"),
            "a roster read failure must be reportable, not substituted"
        );
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .expect("once");
        assert!(
            once.contains("if let Some(next) = current_subscribe_accounts"),
            "resub check must be skipped when the roster could not be read"
        );
        assert!(
            once.contains("initial_subscribe_accounts"),
            "connect-time set must use the seeded-fallback helper"
        );
    }

    #[tokio::test]
    async fn connect_time_roster_fallback_keeps_pack_wallets_subscribed() {
        // A failed roster read at connect time has nothing subscribed to keep,
        // so it must fall back to the seeded roster, never to an empty set.
        let seeded = pack_wallet_keys(&PackRoster::seeded());
        assert!(!seeded.is_empty(), "seeded roster must carry pack wallets");
        let accounts = subscribe_accounts(&empty_follow(), &seeded);
        let req = subscribe_request(&accounts, None);
        assert!(
            req.transactions.contains_key("packs"),
            "fallback must still produce a packs filter: {:?}",
            req.transactions.keys()
        );
        for key in &seeded {
            assert!(accounts.contains(key), "missing pack wallet {key}");
        }
    }

    #[test]
    fn reconnect_reasons_log_the_cause_chain_not_just_the_outer_context() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let forever = prod
            .split("pub async fn run_yellowstone_forever")
            .nth(1)
            .expect("forever")
            .split("async fn run_yellowstone_once")
            .next()
            .expect("body");
        assert!(
            forever.contains("{error:#}"),
            "to_string() drops the cause and logs only \"yellowstone connect\""
        );
        assert!(
            !forever.contains("redact_error_urls(&error.to_string())"),
            "reconnect reason must not be the outermost context alone"
        );
        assert!(
            forever.contains("redact_error_urls"),
            "the widened error must still be redacted"
        );
    }

    #[test]
    fn error_chain_render_is_redacted() {
        let inner = crate::url_free_error("transport error connecting to https://secret.invalid/k");
        let outer = Err::<(), _>(inner).context("yellowstone connect").unwrap_err();
        let rendered = crate::redact_error_urls(&format!("{outer:#}"));
        assert!(
            rendered.contains("yellowstone connect"),
            "outer context must survive: {rendered}"
        );
        assert!(
            rendered.contains("transport error"),
            "cause must be visible: {rendered}"
        );
        assert!(!rendered.contains("secret.invalid"), "{rendered}");
        assert!(!rendered.contains("https://"), "{rendered}");
    }

    #[test]
    fn primary_spawns_recovery_from_the_resume_slot_not_before_the_loop() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .expect("once");
        assert!(
            once.contains("recovery_plan_after_reconnect"),
            "recovery window must be built from the resume slot"
        );
        assert!(
            once.contains("pending_recovery_head"),
            "recovery spawn must wait for the primary to report a slot"
        );
        let spawn_at = once
            .find("spawn_recovery_sidecar")
            .expect("must spawn recovery");
        let loop_at = once.find("loop {").expect("subscribe loop");
        assert!(
            spawn_at > loop_at,
            "eager spawn before the loop cannot know where the stream resumes"
        );
    }

    #[test]
    fn live_account_resub_is_from_slot_none_and_starts_growth_sidecar() {
        let before = vec![DBC.to_owned()];
        let after = vec![DBC.to_owned(), pk(2).to_string()];
        assert_eq!(live_account_resub(&before, &before), None);
        let next = live_account_resub(&after, &before).expect("changed");
        assert_eq!(next, after);
        let req = primary_subscribe_request(&next);
        assert_eq!(req.from_slot, None);
        let rec = recovery_plan_after_account_growth(&before, &after, 100, None).expect("growth");
        assert_eq!(rec.accounts, vec![pk(2).to_string()]);
        assert_eq!(rec.from_slot, 100 - RECOVERY_REWIND_SLOTS);
        assert_eq!(rec.until_slot, 100);
    }

    #[test]
    fn recovery_plan_after_account_growth_none_when_only_shrink() {
        let before = vec![DBC.to_owned(), pk(2).to_string()];
        let after = vec![DBC.to_owned()];
        assert!(recovery_plan_after_account_growth(&before, &after, 100, None).is_none());
        assert!(live_account_resub(&after, &before).is_some());
    }

    #[test]
    fn resub_from_slot_rewinds_32_and_covers_next_slot_hop() {
        let tip = 441_272_378;
        let hop = tip - 1;
        let rewind = resub_from_slot(Some(tip), None).expect("rewind");
        assert_eq!(rewind, tip - RESUB_REWIND_SLOTS);
        assert!(rewind <= hop, "rewind {rewind} must include hop slot {hop}");
        let req = subscribe_request(&[DBC.to_owned()], Some(rewind));
        assert_eq!(req.from_slot, Some(rewind));
        assert_ne!(req.from_slot, None);
    }

    #[test]
    fn resub_from_slot_clamps_to_first_available() {
        let tip = 1_000u64;
        let first = 990;
        assert_eq!(resub_from_slot(Some(tip), Some(first)), Some(first));
        assert_eq!(resub_from_slot(None, Some(1)), None);
    }

    #[test]
    fn account_set_resub_plan_rewinds_and_marks_catchup() {
        // Rewritten: growth rewind is a recovery sidecar; primary stays from_slot None.
        let before = vec![DBC.to_owned()];
        let after = vec![DBC.to_owned(), pk(2).to_string()];
        let rec = recovery_plan_after_account_growth(&before, &after, 100, None).expect("growth");
        assert_eq!(rec.accounts, vec![pk(2).to_string()]);
        assert_eq!(rec.from_slot, 100 - RECOVERY_REWIND_SLOTS);
        assert_eq!(rec.until_slot, 100);
        let primary = primary_subscribe_request(&after);
        assert_eq!(primary.from_slot, None);
        assert!(
            !is_catchup(primary.from_slot, Some(100), 99),
            "primary live request is never catchup"
        );
    }

    #[test]
    fn account_set_resub_in_loop_is_not_from_slot_none() {
        // Rewritten: live socket is from_slot None; rewind is recovery sidecar only.
        let live = primary_subscribe_request(&[DBC.to_owned()]);
        assert_eq!(live.from_slot, None);
        let rec = recovery_plan_after_reconnect(&[DBC.to_owned()], 1_000, 1_040, None).expect("p");
        assert_eq!(rec.from_slot, 1_000 - RECOVERY_REWIND_SLOTS);
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .expect("once");
        assert!(
            !once.contains("account_set_resub_plan"),
            "primary must not call account_set_resub_plan"
        );
        assert!(
            once.contains("live_account_resub") || once.contains("live_resub_and_growth"),
            "account-set change must use live resub"
        );
        assert!(
            once.contains("primary_subscribe_request"),
            "live-only request helper must exist"
        );
    }

    #[test]
    fn subscribe_request_omits_empty_packs_filter() {
        let req = subscribe_request(&[DBC.to_owned()], None);
        assert!(
            !req.transactions.contains_key("packs"),
            "empty packs include is a firehose"
        );
    }

    #[test]
    fn subscribe_request_has_dbc_and_packs_filters_without_pumpswap() {
        let pack = pk(9).to_string();
        let accounts = subscribe_accounts(&empty_follow(), std::slice::from_ref(&pack));
        let req = subscribe_request(&accounts, None);
        assert!(
            req.transactions.contains_key("dbc"),
            "{:?}",
            req.transactions.keys()
        );
        assert!(
            req.transactions.contains_key("packs"),
            "{:?}",
            req.transactions.keys()
        );
        let dbc = &req.transactions["dbc"].account_include;
        let packs = &req.transactions["packs"].account_include;
        assert!(dbc.contains(&DBC.to_owned()), "{dbc:?}");
        assert!(packs.contains(&pack), "{packs:?}");
        for key in all_included(&req) {
            assert_ne!(key, PUMPSWAP, "PumpSwap must not appear in account_include");
        }
    }

    #[test]
    fn stall_after_true_when_silence_is_5s() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(5);
        assert!(stall_after(t0, t1, Duration::from_secs(5)));
    }

    #[test]
    fn stall_after_false_before_5s() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(4_999);
        assert!(!stall_after(t0, t1, Duration::from_secs(5)));
    }

    #[test]
    fn catchup_from_slot_is_not_live() {
        assert!(!is_catchup(None, Some(10), 10));
        assert!(is_catchup(Some(5), Some(10), 9));
        assert!(!is_catchup(Some(5), Some(10), 10));
        assert!(is_catchup(Some(5), None, 9), "fail closed without live tip");
        assert!(!allow_entry_buy(false), "not-fresh must not enter");
        assert!(allow_entry_buy(true), "fresh may enter");
    }

    #[test]
    fn after_marked_live_later_tx_without_tip_stays_live() {
        let after_heuristic = catchup_after_tx(false, Some(100), None, 250);
        assert!(
            !after_heuristic,
            "after marked live, a later tx with live_tip=None must stay live"
        );
    }

    #[test]
    fn catchup_stays_true_until_marked_live_when_tip_unknown() {
        assert!(
            catchup_after_tx(true, Some(100), None, 250),
            "fail closed only while actually replaying"
        );
    }

    #[test]
    fn live_flips_catchup_on_only_when_slot_behind_known_tip() {
        assert!(catchup_after_tx(false, Some(100), Some(500), 400));
        assert!(!catchup_after_tx(false, Some(100), Some(500), 500));
        assert!(!catchup_after_tx(false, Some(100), Some(500), 501));
    }

    #[test]
    fn second_identical_sig_is_dropped() {
        let mut seen = SeenSignatures::new(4096);
        assert!(seen.admit("5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d"));
        assert!(
            !seen.admit("5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d"),
            "second identical sig must be dropped at ingress"
        );
        assert!(seen.admit("other-sig"));
    }

    #[test]
    fn seen_signatures_rejects_sig_after_reconnect_same_instance() {
        let mut seen = SeenSignatures::new(SEEN_SIG_CAP);
        assert_eq!(SEEN_SIG_CAP, 4096);
        assert!(seen.admit("reconnect-overlap-sig"));
        // same object handed into a second run_yellowstone_once after reconnect
        assert!(
            !seen.admit("reconnect-overlap-sig"),
            "reconnect/from_slot overlap must not re-dispatch the same sig"
        );
    }

    #[test]
    fn seen_signatures_is_process_lifetime_not_per_connection() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().expect("prod");
        let forever = prod
            .split("pub async fn run_yellowstone_forever")
            .nth(1)
            .expect("forever")
            .split("async fn run_yellowstone_once")
            .next()
            .expect("once after forever");
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .expect("once");
        assert!(
            forever.contains("SeenSignatures::new"),
            "SeenSignatures must be created in run_yellowstone_forever (process lifetime)"
        );
        assert!(
            !once.contains("SeenSignatures::new"),
            "run_yellowstone_once must not construct a fresh SeenSignatures on reconnect"
        );
    }

    #[test]
    fn checkpoint_observe_only_moves_forward() {
        let ck = SlotCheckpoint::new(50);
        assert_eq!(ck.observe(40), 50);
        assert_eq!(ck.observe(60), 60);
        assert_eq!(ck.observe(59), 60);
    }

    #[test]
    fn checkpoint_failed_save_restores_dirty_for_retry() {
        let ck = SlotCheckpoint::new(0);
        ck.observe(88);
        assert_eq!(ck.take_dirty(), Some(88));
        assert_eq!(ck.take_dirty(), None, "take_dirty clears the flag");
        ck.restore_dirty();
        assert_eq!(
            ck.take_dirty(),
            Some(88),
            "failed save must retry the same max"
        );
    }

    #[test]
    fn checkpoint_flush_restores_dirty_on_save_error() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let flush = prod
            .split("async fn flush_slot_checkpoint")
            .nth(1)
            .expect("flush")
            .split("fn health_lock")
            .next()
            .expect("flush body");
        assert!(
            flush.contains("restore_dirty"),
            "save error must restore dirty for the next tick"
        );
        assert!(
            flush.contains("is_err()"),
            "flush must check save_last_ys_slot error"
        );
        assert!(
            !flush.contains("let _ = store.save_last_ys_slot"),
            "must not discard save errors"
        );
    }

    #[test]
    fn same_signature_live_then_recovery_admits_once() {
        let mut seen = SeenSignatures::new(SEEN_SIG_CAP);
        assert!(seen.admit(
            "cDv9LeqsXDk3dGQgiDfjFRBveGX6ACEUKVMoTeTTftDBJKEBJ7rq4agsanxenab3VFujAsY6BcfpgnsyE69GAM8"
        ));
        assert!(!seen.admit(
            "cDv9LeqsXDk3dGQgiDfjFRBveGX6ACEUKVMoTeTTftDBJKEBJ7rq4agsanxenab3VFujAsY6BcfpgnsyE69GAM8"
        ));
    }

    #[test]
    fn live_dispatch_freshness_independent_of_recovery_active() {
        let live_head = 441_300_073u64;
        let clip = 441_300_073u64;
        let recovery_still_at = 441_297_828u64;
        assert!(recovery_still_at < clip);
        assert!(is_fresh(live_head, clip));
    }

    #[test]
    fn primary_forever_does_not_pass_loaded_slot_to_subscribe() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .unwrap_or(prod);
        assert!(
            !once.contains("subscribe_request(&accounts, from_slot)"),
            "primary must not subscribe from persisted slot"
        );
        assert!(
            once.contains("primary_subscribe_request"),
            "primary subscribe must use live request"
        );
    }

    #[test]
    fn primary_loop_must_not_rewind_live_request() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        assert!(
            !prod.contains("subscribe_request(&accounts, from_slot)"),
            "primary subscribe must not pass persisted from_slot"
        );
        assert!(
            prod.contains("primary_subscribe_request"),
            "subscribe loop must use live-only request"
        );
    }

    #[test]
    fn stall_uses_any_activity_and_15s() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        assert!(prod.contains("STREAM_STALL") || prod.contains("health::STREAM_STALL"));
        assert!(!prod.contains("const SLOT_STALL: Duration = Duration::from_secs(5)"));
    }

    #[test]
    fn subscribe_ping_reply_uses_id_when_present() {
        assert_eq!(subscribe_ping_reply_id(Some(7)), 7);
        assert_eq!(subscribe_ping_reply_id(None), 1);
    }

    #[test]
    fn subscribe_ping_sidecar_uses_same_id_helper_as_primary() {
        assert_eq!(subscribe_ping_reply_id(None), 1);
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let sidecar = prod
            .split("async fn recovery_sidecar_inner")
            .nth(1)
            .expect("sidecar inner");
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .expect("once");
        assert!(
            once.contains("subscribe_ping_reply_id"),
            "primary ping reply must use subscribe_ping_reply_id"
        );
        assert!(
            sidecar.contains("subscribe_ping_reply_id"),
            "sidecar ping reply must use the same id helper as primary"
        );
        assert!(
            sidecar.contains("SubscribeRequestPing"),
            "sidecar must reply with SubscribeRequestPing"
        );
    }

    #[test]
    fn recovery_subscribe_request_sets_plan_from_slot() {
        let plan =
            recovery_plan_after_reconnect(&[DBC.to_owned()], 1_000, 1_040, None).expect("plan");
        let req = recovery_subscribe_request(&plan);
        assert_eq!(req.from_slot, Some(plan.from_slot));
        assert_ne!(req.from_slot, None);
        let primary = primary_subscribe_request(&plan.accounts);
        assert_eq!(primary.from_slot, None);
    }

    #[test]
    fn recovery_sidecar_must_not_write_live_head() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let sidecar = prod
            .split("async fn recovery_sidecar_inner")
            .nth(1)
            .expect("sidecar inner");
        assert!(
            sidecar.contains("recovery_current"),
            "sidecar may update recovery_current"
        );
        assert!(
            !sidecar.contains("live_head_slot ="),
            "sidecar must not write FeedHealth.live_head_slot"
        );
        assert!(
            sidecar.contains("FeedSource::Recovery"),
            "sidecar envelopes must be Recovery"
        );
    }

    #[test]
    fn freshness_for_envelope_recovery_does_not_advance_live_head() {
        let health = StdMutex::new(FeedHealth {
            live_head_slot: Some(441_300_073),
            ..FeedHealth::default()
        });
        let env = TxEnvelope {
            signature: "rec".into(),
            slot: 441_297_828,
            source: FeedSource::Recovery,
            received: Instant::now(),
            filters: vec!["packs".into()],
            json: serde_json::json!({}),
        };
        assert!(!freshness_for_envelope(&health, &env));
        let h = health.lock().expect("health");
        assert_eq!(h.live_head_slot, Some(441_300_073));
        assert_eq!(h.recovery_current, Some(441_297_828));
    }

    #[tokio::test]
    async fn replace_sidecar_aborts_previous() {
        let mut slot = None;
        let first = tokio::spawn(std::future::pending::<()>());
        replace_sidecar(&mut slot, first);
        let second = tokio::spawn(async {});
        replace_sidecar(&mut slot, second);
        slot.take().expect("second").await.expect("second finished");
    }

    #[tokio::test]
    async fn queue_drop_does_not_admit_signature() {
        let (q, _worker) = IngressQueues::new_with_caps(1, 1);
        let mut seen = SeenSignatures::new(SEEN_SIG_CAP);
        let env = TxEnvelope {
            signature: "dup-sig".into(),
            slot: 1,
            source: FeedSource::Live,
            received: Instant::now(),
            filters: vec!["packs".into()],
            json: serde_json::json!({}),
        };
        assert_eq!(q.try_enqueue(env.clone()), Ok(QueueKind::Priority));
        assert_eq!(q.try_enqueue(env), Err(QueueKind::Priority));
        assert!(
            seen.admit("dup-sig"),
            "failed enqueue must not admit; recovery may still deliver"
        );
    }

    #[test]
    fn recovery_enqueues_until_slot_tx_then_exits() {
        let until = 1_000u64;
        assert!(!recovery_should_exit(until - 1, until));
        assert!(
            !recovery_should_exit(until, until),
            "heartbeat or tx at captured head must stay open for sibling txs"
        );
        assert!(
            recovery_should_exit(until + 1, until),
            "exit only after observed slot moves past until_slot"
        );

        let (q, _worker) = IngressQueues::new();
        let first = TxEnvelope {
            signature: "until-slot-tx-a".into(),
            slot: until,
            source: FeedSource::Recovery,
            received: Instant::now(),
            filters: vec!["packs".into()],
            json: serde_json::json!({}),
        };
        let sibling = TxEnvelope {
            signature: "until-slot-tx-b".into(),
            slot: until,
            source: FeedSource::Recovery,
            received: Instant::now(),
            filters: vec!["packs".into()],
            json: serde_json::json!({}),
        };
        assert_eq!(q.try_enqueue(first), Ok(QueueKind::Priority));
        assert!(
            !recovery_should_exit(until, until),
            "first until_slot tx must not close the sidecar"
        );
        assert_eq!(
            q.try_enqueue(sibling),
            Ok(QueueKind::Priority),
            "later sibling at until_slot still enqueues"
        );
    }

    #[test]
    fn recovery_sidecar_enqueues_before_until_slot_exit() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let sidecar = prod
            .split("async fn recovery_sidecar_inner")
            .nth(1)
            .expect("sidecar inner");
        let enqueue_at = sidecar
            .find("enqueue_or_fault")
            .expect("sidecar must enqueue before exit");
        let exit_at = sidecar
            .find("recovery_should_exit")
            .expect("sidecar must exit via recovery_should_exit");
        assert!(
            enqueue_at < exit_at,
            "until_slot tx must enqueue before the exit check"
        );
        assert!(
            !sidecar.contains("had_tx"),
            "exit must not close on the first until_slot tx"
        );
        assert!(
            !sidecar.contains("notify_one"),
            "recovery must not notify primary replace"
        );
    }

    #[test]
    fn recovery_sidecar_replies_to_server_ping() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let sidecar = prod
            .split("async fn recovery_sidecar_inner")
            .nth(1)
            .expect("sidecar inner");
        assert!(
            sidecar.contains("subscribe_ping_reply_id"),
            "sidecar must use the same ping id helper as primary"
        );
        assert!(
            sidecar.contains("SubscribeRequestPing"),
            "sidecar must reply with SubscribeRequestPing"
        );
        assert!(
            sidecar.contains("UpdateOneof::Ping"),
            "sidecar must handle server pings"
        );
        assert!(
            !sidecar.contains("_sink"),
            "sidecar must keep the subscribe sink to reply"
        );
    }

    #[test]
    fn recovery_sidecar_tapes_incomplete_when_stream_ends_before_until_slot() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let sidecar = prod
            .split("async fn recovery_sidecar_inner")
            .nth(1)
            .expect("sidecar inner");
        assert!(
            sidecar.contains("recovery_incomplete"),
            "stream end before until_slot must tape recovery_incomplete"
        );
        assert!(
            sidecar.contains("insert_tape(\"yellowstone\""),
            "incomplete tape kind is yellowstone"
        );
    }

    #[test]
    fn recovery_queue_drop_does_not_notify_replace() {
        assert!(should_replace_primary_on_queue_drop(FeedSource::Live));
        assert!(!should_replace_primary_on_queue_drop(FeedSource::Recovery));
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let sidecar = prod
            .split("async fn recovery_sidecar_inner")
            .nth(1)
            .expect("sidecar inner");
        assert!(
            !sidecar.contains("notify_one") && !sidecar.contains("notified()"),
            "recovery saturation must not abort the live socket"
        );
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .expect("once");
        assert!(
            !once.contains("notified()"),
            "primary replace notify is live-only via enqueue_or_fault bail"
        );
    }

    #[tokio::test]
    async fn unary_lag_one_sample_per_iteration_does_not_false_replace() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        for slot in [100u64, 101, 102, 103] {
            tx.try_send(slot).unwrap();
        }
        let health = StdMutex::new(FeedHealth {
            live_head_slot: Some(90),
            ..FeedHealth::default()
        });
        let mut streak = 0u32;
        let head = take_one_unary_sample(&mut rx).expect("one queued sample");
        assert!(
            !apply_unary_lag_sample(&health, &mut streak, head),
            "a single unary sample must not lag_replace"
        );
        assert_eq!(streak, 1);
        assert!(
            rx.try_recv().is_ok(),
            "burst remainder must stay queued for later iterations"
        );
    }

    #[test]
    fn unary_connect_retries_on_later_ticks() {
        let prod = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("prod");
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .expect("once");
        assert!(
            !once.contains("channel::<u64>(4)"),
            "cap-4 unary burst drain after roster load is the bug"
        );
        assert!(
            once.contains("take_one_unary_sample"),
            "subscribe loop must apply at most one unary sample per iteration"
        );
        let unary = prod
            .split("async fn run_unary_lag_task")
            .nth(1)
            .expect("unary task");
        assert!(
            unary.contains("connect_geyser"),
            "unary connect must retry inside the tick loop"
        );
        assert!(
            unary.contains("continue"),
            "connect failure must not disable lag telemetry for the session"
        );
    }

    #[test]
    fn yellowstone_gap_tape_formats_from_to_duration() {
        let row = yellowstone_gap_tape(100, 250, Duration::from_secs(15));
        assert_eq!(row.kind, "yellowstone_gap");
        assert!(
            row.reason.contains("100..250"),
            "reason must include from..to: {}",
            row.reason
        );
        assert!(
            row.reason.contains("15000") || row.reason.contains("15s"),
            "reason must include duration: {}",
            row.reason
        );
        assert!(row.mint.is_none());
    }

    #[test]
    fn stall_gap_from_equals_to_last_slot_not_connect_tip() {
        let (from, to) = stall_gap_slots(Some(100), Some(50));
        assert_eq!(
            (from, to),
            (100, 100),
            "stall must not span to connect-time live_tip"
        );
        let row = yellowstone_gap_tape(from, to, Duration::from_secs(5));
        assert_eq!(row.kind, "yellowstone_gap");
        assert!(
            row.reason.contains("100..100"),
            "stall tape is a point plus duration: {}",
            row.reason
        );
        assert!(
            row.reason.contains("5000") || row.reason.contains("5s"),
            "stall tape must include duration: {}",
            row.reason
        );
    }

    #[test]
    fn stall_gap_falls_back_to_from_slot_when_no_last_slot() {
        assert_eq!(stall_gap_slots(None, Some(77)), (77, 77));
        assert_eq!(stall_gap_slots(None, None), (0, 0));
    }

    #[test]
    fn stall_gap_tape_does_not_use_connect_time_live_tip() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().expect("prod");
        let once = prod
            .split("async fn run_yellowstone_once")
            .nth(1)
            .expect("once");
        let stall = once
            .split("stall_tick.tick()")
            .nth(1)
            .expect("stall tick")
            .split("ping_tick.tick()")
            .next()
            .expect("before ping");
        assert!(
            stall.contains("stall_gap_slots"),
            "stall tape must use stall_gap_slots, not live_tip"
        );
        assert!(
            stall.contains("STREAM_STALL"),
            "stall must use 15s STREAM_STALL, not 5s SLOT_STALL"
        );
        assert!(
            !stall.contains("yellowstone_gap_tape(live_tip")
                && !stall.contains("stall_gap_slots(live_tip"),
            "stall yellowstone_gap must not use connect-time live_tip as to_slot"
        );
        assert!(
            once.contains("yellowstone_gap_tape(saved, first"),
            "clamp-to-first_available stays saved..first_available"
        );
    }

    #[test]
    fn stream_drop_keeps_follow() {
        let follow = seed_launcher(pk(1), 7);
        let kept = keep_follow_on_drop(&follow);
        assert_eq!(kept, follow);
        assert_eq!(kept.hot.len(), 1);
    }

    #[test]
    fn yellowstone_runtime_path_is_not_invoked_from_tests() {
        let src = include_str!("mod.rs");
        let test_src = src.split("#[cfg(test)]").nth(1).expect("tests");
        assert!(
            !test_src.contains("GeyserGrpcClient") && !test_src.contains(".connect()"),
            "lib tests must not construct a Yellowstone client"
        );
        let prod = src.split("#[cfg(test)]").next().expect("prod");
        assert!(
            !prod.contains("follow.hot.clear") && !prod.contains("hot.clear("),
            "reconnect must not clear follow"
        );
        assert!(
            !prod.contains("%endpoint") && !prod.contains("endpoint ="),
            "must not log the Yellowstone URL"
        );
        assert!(prod.contains("stall_after"), "stall teardown must be wired");
        assert!(
            prod.contains("yellowstone_gap"),
            "stall/clamp must tape yellowstone_gap"
        );
        assert!(
            prod.contains("save_last_ys_slot") && prod.contains("load_last_ys_slot"),
            "last slot must persist across reconnect"
        );
        assert!(
            prod.contains("try_enqueue"),
            "decode/entry must leave the subscribe task via a channel"
        );
        assert!(
            !prod.contains("PUMPSWAP.to_owned()") && !prod.contains("PUMPSWAP.to_string()"),
            "idle subscribe must not include PumpSwap"
        );
        assert!(
            !prod.contains("x_token") || !prod.contains("%x_token") && !prod.contains("x_token ="),
            "must not log the Yellowstone token"
        );
    }

    #[tokio::test]
    async fn empty_db_without_seed_stays_empty() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let follow = load_or_seed_follow(&store, None, 10).await.unwrap();
        assert!(follow.hot.is_empty());
        assert!(follow.pin.is_none());
    }

    #[tokio::test]
    async fn empty_db_with_seed_persists_launcher() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let seed = pk(3).to_string();
        let follow = load_or_seed_follow(&store, Some(&seed), 11).await.unwrap();
        assert_eq!(follow.hot.len(), 1);
        assert_eq!(follow.hot[0].pubkey, pk(3));
        let (reloaded, _) = store.load_follow().await.unwrap();
        assert_eq!(reloaded.hot[0].pubkey, pk(3));
    }

    #[tokio::test]
    async fn existing_follow_ignores_seed() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        store.save_follow(&seed_launcher(pk(1), 1)).await.unwrap();
        let follow = load_or_seed_follow(&store, Some(&pk(9).to_string()), 12)
            .await
            .unwrap();
        assert_eq!(follow.hot.len(), 1);
        assert_eq!(follow.hot[0].pubkey, pk(1));
    }

    #[tokio::test]
    async fn yellowstone_gap_inserts_findable_tape_row() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let row = yellowstone_gap_tape(10, 20, Duration::from_millis(5_000));
        store
            .insert_tape(&row.kind, &row.reason, None)
            .await
            .unwrap();
        let tape = store.load_tape().await.unwrap();
        assert_eq!(tape.len(), 1);
        assert_eq!(tape[0].kind, "yellowstone_gap");
        assert!(
            tape[0].reason.contains("10..20"),
            "dashboard must find from..to in reason: {}",
            tape[0].reason
        );
    }

    #[tokio::test]
    async fn empty_endpoint_park_never_completes() {
        let result =
            tokio::time::timeout(Duration::from_millis(50), park_empty_yellowstone()).await;
        assert!(result.is_err(), "empty endpoint park must not complete");
    }

    #[test]
    fn pool_sends_are_offloaded_from_subscribe() {
        let mint = pk(1);
        let pool = pk(2);
        assert!(should_offload_exec(&Decoded::Pool(PoolOp::CreatePool {
            mint,
            pool
        })));
        assert!(should_offload_exec(&Decoded::Pool(PoolOp::Withdraw {
            pool
        })));
        assert!(!should_offload_exec(&Decoded::Moves(Vec::new())));
        assert!(!should_offload_exec(&Decoded::DbcCreate {
            signer: pk(1),
            mint,
            curve: None
        }));
        assert!(!should_offload_exec(&Decoded::Ignore));
    }

    const TOKEN_KEG: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

    fn proto_token_balance(
        owner: &Pubkey,
        mint: &Pubkey,
        amount: &str,
        account_index: u32,
    ) -> yellowstone_grpc_proto::prelude::TokenBalance {
        yellowstone_grpc_proto::prelude::TokenBalance {
            account_index,
            mint: mint.to_string(),
            owner: owner.to_string(),
            program_id: TOKEN_KEG.into(),
            ui_token_amount: Some(yellowstone_grpc_proto::prelude::UiTokenAmount {
                ui_amount: 0.0,
                decimals: 6,
                amount: amount.into(),
                ui_amount_string: String::new(),
            }),
        }
    }

    #[test]
    fn token_bal_json_includes_owner_and_ui_token_amount() {
        let owner = pk(3);
        let mint = pk(9);
        let v = token_bal_json(&proto_token_balance(&owner, &mint, "13660000", 2));
        assert_eq!(v["owner"], owner.to_string(), "decode needs owner: {v}");
        assert_eq!(
            v["uiTokenAmount"]["amount"], "13660000",
            "decode needs uiTokenAmount.amount: {v}"
        );
        assert_eq!(
            v["uiTokenAmount"]["decimals"], 6,
            "decode needs decimals: {v}"
        );
        assert_eq!(v["mint"], mint.to_string());
        assert_eq!(v["programId"], TOKEN_KEG);
        assert_eq!(v["accountIndex"], 2);
    }

    #[test]
    fn proto_token_balance_json_decodes_atub_3mo6_first_buy() {
        let roster = crate::detect::PackRoster::seeded();
        let pair = roster.packs[0].opener_pairs[0];
        let (atub, mo6) = (pair.a, pair.b);
        let mint = pk(9);
        let pool = pk(7);
        let buy = crate::detect::ix::anchor_disc("buy").to_vec();
        let post = vec![
            token_bal_json(&proto_token_balance(&atub, &mint, "13660000", 2)),
            token_bal_json(&proto_token_balance(&mo6, &mint, "13290000", 2)),
        ];
        let json = serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": [
                        atub.to_string(),
                        pool.to_string(),
                        mint.to_string(),
                        crate::constants::WSOL,
                        PUMPSWAP,
                        TOKEN_KEG,
                        mo6.to_string()
                    ],
                    "instructions": [{
                        "programIdIndex": 4,
                        "accounts": [1, 0, 0, 2, 3],
                        "data": buy
                    }]
                }
            },
            "meta": {
                "preBalances": [40_000_000_000u64, 0, 0, 0, 1, 1, 0],
                "postBalances": [35_000_000_000u64, 0, 0, 0, 1, 1, 0],
                "preTokenBalances": [],
                "postTokenBalances": post
            },
            "blockTime": 5
        });
        let out = decode_tx_with(&json, &roster, &[]);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::PackFirstBuy { pack, evidence, .. }
                    if *pack == crate::detect::PackId::A && evidence.mint == mint
            )),
            "proto TokenBalance → token_bal_json → decode must yield PackFirstBuy, got {out:?}"
        );
    }
}
