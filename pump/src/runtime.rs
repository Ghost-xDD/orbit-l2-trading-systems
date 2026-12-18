use crate::store::Store;
use crate::types::{GlobalDefaults, LeaderSource, SenderConfig};
use alloy::primitives::Address;
use anyhow::Result;
use arc_swap::ArcSwap;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct RuntimeSnapshot {
    pub armed: bool,
    pub killed: bool,
    pub defaults: GlobalDefaults,
    pub senders: HashMap<Address, SenderConfig>,
    pub treasuries: HashMap<Address, crate::types::TreasuryConfig>,
    pub callback_sinks: HashMap<Address, crate::types::CallbackSink>,
    pub hoppers: HashSet<Address>,
    pub auto_arm_from_drips: bool,
    pub copy_leftover: bool,
    pub copy_callback: bool,
    pub feed_healthy: bool,
}

impl RuntimeSnapshot {
    pub fn copy_rail_on(&self, source: LeaderSource) -> bool {
        match source {
            LeaderSource::Callback => self.copy_callback,
            _ => self.copy_leftover,
        }
    }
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

    pub fn watched_enabled(&self) -> HashSet<Address> {
        self.snapshot()
            .senders
            .values()
            .filter(|sender| sender.enabled)
            .map(|sender| sender.address)
            .collect()
    }

    pub fn watch_set(&self) -> HashSet<Address> {
        let snap = self.snapshot();
        let mut set = HashSet::new();
        for sender in snap.senders.values().filter(|s| s.enabled) {
            set.insert(sender.address);
        }
        for treasury in snap.treasuries.values().filter(|t| t.enabled) {
            set.insert(treasury.address);
        }
        set.extend(snap.hoppers.iter().copied());
        set
    }

    pub fn callback_sink_set(&self) -> HashSet<Address> {
        self.snapshot()
            .callback_sinks
            .values()
            .filter(|sink| sink.enabled)
            .map(|sink| sink.address)
            .collect()
    }

    pub fn callback_known_sinks(&self) -> Vec<Address> {
        self.snapshot().callback_sinks.keys().copied().collect()
    }

    pub async fn reload_from_store(&self, store: &Store) -> Result<()> {
        let mut snapshot = load_snapshot_from_store(store).await?;
        snapshot.feed_healthy = self.snapshot().feed_healthy;
        self.inner.store(Arc::new(snapshot));
        Ok(())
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
}

async fn load_snapshot_from_store(store: &Store) -> Result<RuntimeSnapshot> {
    let globals = store.load_globals().await?;
    let senders = store
        .list_senders()
        .await?
        .into_iter()
        .map(|sender| (sender.address, sender))
        .collect();

    let treasuries = store
        .list_treasuries()
        .await?
        .into_iter()
        .map(|t| (t.address, t))
        .collect();
    let hoppers = store
        .list_hoppers()
        .await?
        .into_iter()
        .map(|hopper| hopper.address)
        .collect();
    let callback_sinks = store
        .list_callback_sinks()
        .await?
        .into_iter()
        .map(|sink| (sink.address, sink))
        .collect();
    let auto_arm_from_drips = store.auto_arm_from_drips().await?;
    let copy_leftover = store.copy_leftover().await?;
    let copy_callback = store.copy_callback().await?;

    Ok(RuntimeSnapshot {
        armed: globals.armed,
        killed: globals.killed,
        defaults: globals.defaults,
        senders,
        treasuries,
        callback_sinks,
        hoppers,
        auto_arm_from_drips,
        copy_leftover,
        copy_callback,
        feed_healthy: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoredGlobals;
    use crate::types::default_exit_profile;
    use tempfile::NamedTempFile;

    #[tokio::test]
    async fn reload_picks_up_new_sender_without_restart() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!(runtime.watched_enabled().is_empty());

        let sender = SenderConfig {
            address: "0x1111111111111111111111111111111111111111"
                .parse()
                .unwrap(),
            enabled: true,
            buy_weth: 0.1,
            gas_gwei: Some(0.2),
            mode: crate::types::ExitMode::Custom,
            exit: default_exit_profile(),
            source: crate::types::LeaderSource::Manual,
            drip_from: None,
            drip_eth: None,
            last_event: None,
        };
        store.upsert_sender(&sender).await.unwrap();

        runtime.reload_from_store(&store).await.unwrap();

        let watched = runtime.watched_enabled();
        assert_eq!(watched.len(), 1);
        assert!(watched.contains(&sender.address));

        let snap = runtime.snapshot();
        assert_eq!(snap.senders.get(&sender.address).unwrap().buy_weth, 0.1);
    }

    #[tokio::test]
    async fn reload_updates_defaults_from_store() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert_eq!(runtime.snapshot().defaults.buy_weth, 0.005);
        assert_eq!(runtime.snapshot().defaults.gas_gwei, 0.1);

        store
            .save_globals(&StoredGlobals {
                armed: true,
                killed: false,
                defaults: GlobalDefaults {
                    buy_weth: 0.25,
                    gas_gwei: 0.5,
                    exit: default_exit_profile(),
                },
            })
            .await
            .unwrap();

        runtime.reload_from_store(&store).await.unwrap();

        let snap = runtime.snapshot();
        assert_eq!(snap.defaults.buy_weth, 0.25);
        assert_eq!(snap.defaults.gas_gwei, 0.5);
    }

    #[tokio::test]
    async fn reload_picks_up_copy_rails() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let snap = runtime.snapshot();
        assert!(snap.copy_leftover);
        assert!(snap.copy_callback);
        assert!(snap.copy_rail_on(crate::types::LeaderSource::Drip));
        assert!(snap.copy_rail_on(crate::types::LeaderSource::Callback));

        store.set_copy_leftover(false).await.unwrap();
        store.set_copy_callback(false).await.unwrap();
        runtime.reload_from_store(&store).await.unwrap();
        let snap = runtime.snapshot();
        assert!(!snap.copy_leftover);
        assert!(!snap.copy_callback);
        assert!(!snap.copy_rail_on(crate::types::LeaderSource::Manual));
        assert!(!snap.copy_rail_on(crate::types::LeaderSource::Callback));
    }

    #[tokio::test]
    async fn reload_preserves_feed_healthy() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        assert!(!runtime.snapshot().feed_healthy);

        runtime.set_feed_healthy(true);
        assert!(runtime.snapshot().feed_healthy);

        runtime.reload_from_store(&store).await.unwrap();

        assert!(runtime.snapshot().feed_healthy);
    }

    #[tokio::test]
    async fn watch_set_includes_hopper() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let hopper: Address = "0x4444444444444444444444444444444444444444"
            .parse()
            .unwrap();
        store
            .upsert_hopper(hopper, "drip", 8.0, None)
            .await
            .unwrap();

        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let watched = runtime.watch_set();

        assert!(watched.contains(&hopper));
    }
}
