use crate::store::Store;
use crate::types::{GlobalDefaults, HopperRow, HubConfig, SenderConfig};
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
    pub hubs: HashMap<Address, HubConfig>,
    pub hoppers: HashMap<Address, HopperRow>,
    pub auto_arm_from_drips: bool,
    pub feed_healthy: bool,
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
        let snapshot = self.snapshot();
        let mut watched: HashSet<_> = snapshot
            .senders
            .values()
            .filter(|sender| sender.enabled)
            .map(|sender| sender.address)
            .collect();
        watched.extend(
            snapshot
                .hubs
                .values()
                .filter(|hub| hub.enabled)
                .map(|hub| hub.address),
        );
        watched.extend(snapshot.hoppers.keys().copied());
        watched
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
    let auto_arm_from_drips = store.auto_arm_from_drips().await?;
    let senders = store
        .list_senders()
        .await?
        .into_iter()
        .map(|sender| (sender.address, sender))
        .collect();
    let hubs = store
        .list_hubs()
        .await?
        .into_iter()
        .map(|hub| (hub.address, hub))
        .collect();
    let hoppers = store
        .list_hoppers()
        .await?
        .into_iter()
        .map(|hopper| (hopper.address, hopper))
        .collect();

    Ok(RuntimeSnapshot {
        armed: globals.armed,
        killed: globals.killed,
        defaults: globals.defaults,
        senders,
        hubs,
        hoppers,
        auto_arm_from_drips,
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
            source: crate::types::SenderSource::Manual,
            drip_from: None,
            drip_eth: None,
            last_event: None,
            armed_at: None,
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
        assert_eq!(runtime.snapshot().defaults.buy_weth, 0.05);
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
    async fn watch_set_includes_enabled_hubs_and_hoppers() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_hubs().await.unwrap();
        let hopper: Address = "0x5555555555555555555555555555555555555555"
            .parse()
            .unwrap();
        store.upsert_hopper(hopper, "spinner", 4.0).await.unwrap();

        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let watch = runtime.watch_set();

        assert!(watch.contains(&crate::detect::spinner()));
        assert!(watch.contains(&crate::detect::treasury_7e35()));
        assert!(watch.contains(&crate::detect::working_cap()));
        assert!(watch.contains(&hopper));
    }

    #[tokio::test]
    async fn watch_set_keeps_hubs_visible_when_sender_disabled() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.sync_desk_hubs().await.unwrap();
        let sender = SenderConfig {
            address: "0x1111111111111111111111111111111111111111"
                .parse()
                .unwrap(),
            enabled: false,
            buy_weth: 0.1,
            gas_gwei: Some(0.2),
            mode: crate::types::ExitMode::Custom,
            exit: default_exit_profile(),
            source: crate::types::SenderSource::Manual,
            drip_from: None,
            drip_eth: None,
            last_event: None,
            armed_at: None,
        };
        store.upsert_sender(&sender).await.unwrap();

        let runtime = RuntimeState::load_from_store(&store).await.unwrap();

        assert!(!runtime.watched_enabled().contains(&sender.address));
        assert!(!runtime.watch_set().contains(&sender.address));
        assert!(runtime.watch_set().contains(&crate::detect::spinner()));
    }
}
