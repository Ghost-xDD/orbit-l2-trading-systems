use crate::detect::{HotSet, PointerState};
use crate::store::Store;
use crate::types::{GlobalDefaults, HopperConfig, HopperSource, PointerRole};
use alloy::primitives::{Address, B256};
use anyhow::Result;
use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PointerActivity {
    pub last_smash_unix: Option<i64>,
    pub last_ea5ef189_unix: Option<i64>,
    pub last_hopper_fund_unix: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PointerActivitySet {
    pub treasury: PointerActivity,
    pub operator: PointerActivity,
    pub helper: PointerActivity,
}

#[derive(Debug, Clone)]
pub struct RuntimeSnapshot {
    pub armed: bool,
    pub killed: bool,
    pub feed_healthy: bool,
    pub defaults: GlobalDefaults,
    pub pointers: PointerState,
    pub hot_set: HotSet,
    pub hoppers: HashMap<Address, HopperConfig>,
    pub shooters: HashSet<Address>,
    pub open_tokens: HashSet<Address>,
    pub added_tokens: HashSet<Address>,
    pub dump_blocked: HashSet<Address>,
    pub pending_helper_create: Option<B256>,
    pub relay_shuttles: HashSet<Address>,
    pub seen_symbols: HashSet<String>,
    pub new_ticker_hoppers: HashSet<Address>,
    pub pointer_activity: HashMap<Address, PointerActivity>,
}

impl RuntimeSnapshot {
    pub fn pointer_activity_set(&self) -> PointerActivitySet {
        PointerActivitySet {
            treasury: self.lookup_activity(self.pointers.treasury),
            operator: self.lookup_activity(self.pointers.operator),
            helper: self
                .pointers
                .helper
                .map(|addr| self.lookup_activity(addr))
                .unwrap_or_default(),
        }
    }

    fn lookup_activity(&self, addr: Address) -> PointerActivity {
        self.pointer_activity
            .get(&addr)
            .cloned()
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct RuntimeState {
    inner: Arc<ArcSwap<RuntimeSnapshot>>,
}

impl RuntimeState {
    pub fn new() -> Self {
        Self::with_pointers(PointerState {
            treasury: Address::ZERO,
            operator: Address::ZERO,
            helper: None,
            candidate: None,
        })
    }

    pub fn with_pointers(pointers: PointerState) -> Self {
        Self {
            inner: Arc::new(ArcSwap::from_pointee(RuntimeSnapshot {
                armed: false,
                killed: false,
                feed_healthy: false,
                defaults: GlobalDefaults::default(),
                pointers,
                hot_set: HotSet::new(),
                hoppers: HashMap::new(),
                shooters: HashSet::new(),
                open_tokens: HashSet::new(),
                added_tokens: HashSet::new(),
                dump_blocked: HashSet::new(),
                pending_helper_create: None,
                relay_shuttles: HashSet::new(),
                seen_symbols: HashSet::new(),
                new_ticker_hoppers: HashSet::new(),
                pointer_activity: HashMap::new(),
            })),
        }
    }

    pub fn snapshot(&self) -> Arc<RuntimeSnapshot> {
        self.inner.load_full()
    }

    pub async fn load_from_store(store: &Store) -> Result<Self> {
        let snapshot = load_snapshot_from_store(store).await?;
        Ok(Self {
            inner: Arc::new(ArcSwap::from_pointee(snapshot)),
        })
    }

    pub async fn reload_from_store(&self, store: &Store) -> Result<()> {
        let mut snapshot = load_snapshot_from_store(store).await?;
        let current = self.snapshot();
        snapshot.feed_healthy = current.feed_healthy;
        snapshot.pointers.candidate = current.pointers.candidate.clone();
        snapshot.shooters = current.shooters.clone();
        snapshot.open_tokens = current.open_tokens.clone();
        snapshot.added_tokens = current.added_tokens.clone();
        snapshot.dump_blocked = current.dump_blocked.clone();
        snapshot.pending_helper_create = current.pending_helper_create;
        snapshot.relay_shuttles = current.relay_shuttles.clone();
        snapshot.seen_symbols = current.seen_symbols.clone();
        snapshot.new_ticker_hoppers = current.new_ticker_hoppers.clone();
        snapshot.pointer_activity = current.pointer_activity.clone();
        self.inner.store(Arc::new(snapshot));
        Ok(())
    }

    pub fn apply_globals(&self, globals: crate::store::StoredGlobals) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.armed = globals.armed;
            next.killed = globals.killed;
            next.defaults = globals.defaults.clone();
            Arc::new(next)
        });
    }

    pub fn upsert_hopper(&self, hopper: HopperConfig) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.hot_set
                .upsert(hopper.address, hopper.source, hopper.last_seen_unix);
            next.hot_set.set_enabled(hopper.address, hopper.enabled);
            next.hoppers.insert(hopper.address, hopper.clone());
            Arc::new(next)
        });
    }

    pub fn force_drop_hopper(&self, addr: Address) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.hot_set.force_drop(addr);
            next.hoppers.remove(&addr);
            Arc::new(next)
        });
    }

    pub fn set_feed_healthy(&self, ok: bool) {
        self.inner.rcu(|current| {
            if current.feed_healthy == ok {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.feed_healthy = ok;
            Arc::new(next)
        });
    }

    pub fn set_armed(&self, v: bool) {
        self.inner.rcu(|current| {
            if current.armed == v {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.armed = v;
            Arc::new(next)
        });
    }

    pub fn set_killed(&self, v: bool) {
        self.inner.rcu(|current| {
            if current.killed == v {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.killed = v;
            Arc::new(next)
        });
    }

    pub fn arm_now(&self, addr: Address, source: HopperSource, unix: i64) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.hot_set.upsert(addr, source, unix);
            Arc::new(next)
        });
    }

    pub fn set_candidate(&self, candidate: crate::detect::Candidate) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.pointers.candidate = Some(candidate.clone());
            Arc::new(next)
        });
    }

    pub fn promote_pointer(&self, role: PointerRole, addr: Address) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            match role {
                PointerRole::Treasury => {
                    next.pointers.treasury = addr;
                    if next
                        .pointers
                        .candidate
                        .as_ref()
                        .is_some_and(|c| c.addr == addr)
                    {
                        next.pointers.candidate = None;
                    }
                }
                PointerRole::Operator => next.pointers.operator = addr,
                PointerRole::Helper => next.pointers.helper = Some(addr),
            }
            Arc::new(next)
        });
    }

    pub fn add_shooter(&self, addr: Address) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.shooters.insert(addr);
            Arc::new(next)
        });
    }

    pub fn set_open_token(&self, token: Address) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.open_tokens.insert(token);
            Arc::new(next)
        });
    }

    pub fn mark_added(&self, token: Address) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.added_tokens.insert(token);
            Arc::new(next)
        });
    }

    pub fn block_dump(&self, token: Address) {
        self.inner.rcu(|current| {
            if current.dump_blocked.contains(&token) {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.dump_blocked.insert(token);
            Arc::new(next)
        });
    }

    pub fn set_pending_helper_create(&self, tx_hash: B256) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.pending_helper_create = Some(tx_hash);
            Arc::new(next)
        });
    }

    pub fn note_relay_shuttle(&self, addr: Address) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.relay_shuttles.insert(addr);
            Arc::new(next)
        });
    }

    pub fn set_all_hopper_buy_weth(&self, buy_weth: f64) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            for hopper in next.hoppers.values_mut() {
                hopper.buy_weth = buy_weth;
            }
            Arc::new(next)
        });
    }

    pub fn set_pointers(&self, pointers: PointerState) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            let candidate = next.pointers.candidate.clone();
            next.pointers = pointers.clone();
            if next.pointers.candidate.is_none() {
                next.pointers.candidate = candidate;
            }
            Arc::new(next)
        });
    }

    /// After Instant fill, off the send path. Failure / empty symbol → no badge.
    /// First time this symbol is seen in-process → badge that hopper. Never skips a buy.
    pub fn note_symbol(&self, hopper: Address, symbol: Option<String>) {
        let Some(symbol) = symbol.filter(|value| !value.trim().is_empty()) else {
            return;
        };
        self.inner.rcu(|current| {
            if current.seen_symbols.contains(&symbol) {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.seen_symbols.insert(symbol.clone());
            next.new_ticker_hoppers.insert(hopper);
            Arc::new(next)
        });
    }

    pub fn note_pointer_smash(&self, addr: Address, unix: i64) {
        self.patch_pointer_activity(addr, |activity| activity.last_smash_unix = Some(unix));
    }

    pub fn note_pointer_ea5ef189(&self, addr: Address, unix: i64) {
        self.patch_pointer_activity(addr, |activity| activity.last_ea5ef189_unix = Some(unix));
    }

    pub fn note_pointer_hopper_fund(&self, addr: Address, unix: i64) {
        self.patch_pointer_activity(addr, |activity| activity.last_hopper_fund_unix = Some(unix));
    }

    fn patch_pointer_activity(&self, addr: Address, patch: impl Fn(&mut PointerActivity)) {
        if addr.is_zero() {
            return;
        }
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            patch(next.pointer_activity.entry(addr).or_default());
            Arc::new(next)
        });
    }
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self::new()
    }
}

async fn load_snapshot_from_store(store: &Store) -> Result<RuntimeSnapshot> {
    let globals = store.load_globals().await?;
    let hopper_rows = store.list_hoppers().await?;
    let pointers = store.load_pointers().await?.unwrap_or(PointerState {
        treasury: Address::ZERO,
        operator: Address::ZERO,
        helper: None,
        candidate: None,
    });

    let mut hot_set = HotSet::new();
    let mut hoppers = HashMap::new();
    for hopper in hopper_rows {
        hot_set.upsert(hopper.address, hopper.source, hopper.last_seen_unix);
        hot_set.set_enabled(hopper.address, hopper.enabled);
        hoppers.insert(hopper.address, hopper);
    }

    Ok(RuntimeSnapshot {
        armed: globals.armed,
        killed: globals.killed,
        feed_healthy: false,
        defaults: globals.defaults,
        pointers,
        hot_set,
        hoppers,
        shooters: HashSet::new(),
        open_tokens: HashSet::new(),
        added_tokens: HashSet::new(),
        dump_blocked: HashSet::new(),
        pending_helper_create: None,
        relay_shuttles: HashSet::new(),
        seen_symbols: HashSet::new(),
        new_ticker_hoppers: HashSet::new(),
        pointer_activity: HashMap::new(),
    })
}
