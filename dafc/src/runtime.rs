use crate::detect::HotSet;
use crate::store::Store;
use crate::types::{GlobalDefaults, HopperConfig, HopperSource};
use alloy::primitives::Address;
use anyhow::Result;
use arc_swap::ArcSwap;
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct RuntimeSnapshot {
    pub armed: bool,
    pub killed: bool,
    pub defaults: GlobalDefaults,
    pub feed_healthy: bool,
    pub base_feed_healthy: bool,
    pub hoppers: HashMap<Address, HopperConfig>,
    pub hot: HashSet<Address>,
    pub hot_set: HotSet,
}

#[derive(Clone)]
pub struct RuntimeState {
    inner: Arc<ArcSwap<RuntimeSnapshot>>,
}

impl RuntimeState {
    pub async fn load_from_store(store: &Store) -> Result<Self> {
        let snapshot = load_snapshot_from_store(store).await?;
        Ok(Self {
            inner: Arc::new(ArcSwap::from_pointee(snapshot)),
        })
    }

    pub fn snapshot(&self) -> Arc<RuntimeSnapshot> {
        self.inner.load_full()
    }

    pub fn hot_set(&self) -> HotSet {
        self.snapshot().hot_set.clone()
    }

    pub async fn reload_from_store(&self, store: &Store) -> Result<()> {
        let mut snapshot = load_snapshot_from_store(store).await?;
        snapshot.feed_healthy = self.snapshot().feed_healthy;
        snapshot.base_feed_healthy = self.snapshot().base_feed_healthy;
        self.inner.store(Arc::new(snapshot));
        Ok(())
    }

    pub fn force_drop_hopper(&self, addr: Address) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.hot_set.force_drop(addr);
            next.hoppers.remove(&addr);
            let now = Utc::now().timestamp();
            next.hot = next.hot_set.watch_from(now, next.defaults.ttl_secs);
            Arc::new(next)
        });
    }

    pub fn apply_globals(&self, globals: crate::store::StoredGlobals) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.armed = globals.armed;
            next.killed = globals.killed;
            next.defaults = globals.defaults.clone();
            let now = Utc::now().timestamp();
            next.hot = next.hot_set.watch_from(now, next.defaults.ttl_secs);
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

    pub fn set_base_feed_healthy(&self, ok: bool) {
        self.inner.rcu(|current| {
            if current.base_feed_healthy == ok {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.base_feed_healthy = ok;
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
            next.hot = next.hot_set.watch_from(unix, next.defaults.ttl_secs);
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

    pub fn upsert_hopper(&self, hopper: HopperConfig) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.hot_set
                .upsert(hopper.address, hopper.source, hopper.last_seen_unix);
            next.hot_set.set_enabled(hopper.address, hopper.enabled);
            next.hoppers.insert(hopper.address, hopper.clone());
            let now = Utc::now().timestamp();
            next.hot = next.hot_set.watch_from(now, next.defaults.ttl_secs);
            Arc::new(next)
        });
    }
}

async fn load_snapshot_from_store(store: &Store) -> Result<RuntimeSnapshot> {
    let globals = store.load_globals().await?;
    let hopper_rows = store.list_hoppers().await?;
    let now = Utc::now().timestamp();
    let ttl_secs = globals.defaults.ttl_secs;

    let mut hot_set = HotSet::new();
    let mut hoppers = HashMap::new();
    for hopper in hopper_rows {
        hot_set.upsert(hopper.address, hopper.source, hopper.last_seen_unix);
        hot_set.set_enabled(hopper.address, hopper.enabled);
        hoppers.insert(hopper.address, hopper);
    }
    let hot = hot_set.watch_from(now, ttl_secs);

    Ok(RuntimeSnapshot {
        armed: globals.armed,
        killed: globals.killed,
        defaults: globals.defaults,
        feed_healthy: false,
        base_feed_healthy: false,
        hoppers,
        hot,
        hot_set,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoredGlobals;
    use crate::types::{default_exit_profile, exit_profile_for_mode, ExitMode, HopperConfig};

    #[tokio::test]
    async fn reload_picks_up_new_hopper_without_restart() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!(runtime.snapshot().hot.is_empty());

        let hopper = HopperConfig {
            address: "0x1111111111111111111111111111111111111111"
                .parse()
                .unwrap(),
            enabled: true,
            buy_weth: 0.1,
            gas_gwei: Some(0.2),
            mode: ExitMode::Scalp,
            exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
            source: HopperSource::Manual,
            last_seen_unix: chrono::Utc::now().timestamp(),
            last_launch: None,
            chain: "rh".into(),
        };
        store.upsert_hopper(&hopper).await.unwrap();

        runtime.reload_from_store(&store).await.unwrap();

        let snap = runtime.snapshot();
        assert!(snap.hot.contains(&hopper.address));
        assert_eq!(snap.hoppers.get(&hopper.address).unwrap().buy_weth, 0.1);
    }

    #[tokio::test]
    async fn reload_updates_defaults_from_store() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!((runtime.snapshot().defaults.buy_weth - 0.003).abs() < 1e-12);
        assert!((runtime.snapshot().defaults.gas_gwei - 0.1).abs() < 1e-12);

        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults {
                    buy_weth: 0.25,
                    gas_gwei: 0.5,
                    exit: default_exit_profile(),
                    ttl_secs: 72 * 3600,
                    fade_threshold: 5,
                    fade_cooldown_secs: 60,
                },
            })
            .await
            .unwrap();

        runtime.reload_from_store(&store).await.unwrap();

        let snap = runtime.snapshot();
        assert!((snap.defaults.buy_weth - 0.25).abs() < 1e-12);
        assert!((snap.defaults.gas_gwei - 0.5).abs() < 1e-12);
    }

    #[tokio::test]
    async fn reload_preserves_feed_healthy() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!(!runtime.snapshot().feed_healthy);

        runtime.set_feed_healthy(true);
        assert!(runtime.snapshot().feed_healthy);

        runtime.reload_from_store(&store).await.unwrap();

        assert!(runtime.snapshot().feed_healthy);
    }

    #[tokio::test]
    async fn reload_preserves_base_feed_healthy() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!(!runtime.snapshot().base_feed_healthy);

        runtime.set_base_feed_healthy(true);
        assert!(runtime.snapshot().base_feed_healthy);

        runtime.reload_from_store(&store).await.unwrap();

        assert!(runtime.snapshot().base_feed_healthy);
    }

    #[tokio::test]
    async fn upsert_hopper_preserves_arm_now_entries() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let arm_only = Address::from([0xaa; 20]);
        let persisted = Address::from([0xbb; 20]);
        let now = chrono::Utc::now().timestamp();

        let hopper = HopperConfig {
            address: persisted,
            enabled: false,
            buy_weth: 0.02,
            gas_gwei: None,
            mode: ExitMode::Scalp,
            exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
            source: HopperSource::Manual,
            last_seen_unix: now,
            last_launch: None,
            chain: "rh".into(),
        };
        store.upsert_hopper(&hopper).await.unwrap();
        runtime.reload_from_store(&store).await.unwrap();
        runtime.arm_now(arm_only, HopperSource::Rail, now);
        runtime.upsert_hopper(hopper);

        let snap = runtime.snapshot();
        assert!(snap.hot.contains(&arm_only));
        assert!(!snap.hot.contains(&persisted));
        assert_eq!(snap.hoppers.get(&persisted).unwrap().buy_weth, 0.02);
    }

    #[tokio::test]
    async fn apply_globals_preserves_arm_now_entries() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let arm_only = Address::from([0xcc; 20]);
        runtime.arm_now(arm_only, HopperSource::Rail, chrono::Utc::now().timestamp());

        let mut globals = store.load_globals().await.unwrap();
        globals.defaults.buy_weth = 0.01;
        runtime.apply_globals(globals);

        assert!(runtime.snapshot().hot.contains(&arm_only));
        assert!((runtime.snapshot().defaults.buy_weth - 0.01).abs() < 1e-12);
    }
}
