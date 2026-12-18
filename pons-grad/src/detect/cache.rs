use crate::detect::poolkey::LaunchSnapshot;
use crate::runtime::{CachedLaunch, RuntimeState};
use crate::store::{Store, LAUNCH_TTL_SECS};
use alloy::primitives::Address;
use anyhow::Result;
use std::collections::HashMap;

#[derive(Clone)]
pub struct PrefetchCache {
    store: Store,
    runtime: RuntimeState,
}

impl PrefetchCache {
    pub fn new(store: Store, runtime: RuntimeState) -> Self {
        Self { store, runtime }
    }

    pub async fn upsert_launch(&self, snap: LaunchSnapshot, launched_at: i64) -> Result<bool> {
        if snap.pair_token != Address::ZERO {
            return Ok(false);
        }
        self.store.upsert_launch(&snap, launched_at).await?;
        self.runtime.insert_launch(snap, launched_at);
        Ok(true)
    }

    pub fn get_launch(&self, token: Address) -> Option<CachedLaunch> {
        self.runtime.get_launch(token)
    }

    pub async fn mark_seeded(&self, token: Address, seeded_at: i64) -> Result<()> {
        self.store.mark_seeded(token, seeded_at).await?;
        self.runtime
            .set_launch_phase(token, crate::runtime::GradPhase::Seeded);
        Ok(())
    }

    pub async fn boot_load(&self, now: i64) -> Result<usize> {
        self.store.purge_poison_launches().await?;
        let rows = self.store.load_unexpired(now, LAUNCH_TTL_SECS).await?;
        let mut map = HashMap::new();
        for row in rows {
            if crate::detect::create2::is_poison_token(row.snap.token) {
                continue;
            }
            map.insert(
                row.snap.token,
                CachedLaunch {
                    snap: row.snap,
                    launched_at: row.launched_at,
                    phase: if row.seeded_at.is_some() {
                        crate::runtime::GradPhase::Seeded
                    } else {
                        crate::runtime::GradPhase::Curve
                    },
                    cache_hit: true,
                },
            );
        }
        self.runtime.set_launches(map);
        Ok(self.runtime.launches_len())
    }

    pub async fn evict_expired(&self, now: i64) -> Result<u64> {
        let cutoff = now - LAUNCH_TTL_SECS;
        self.runtime.evict_launches_before(cutoff);
        self.store.evict_expired(now, LAUNCH_TTL_SECS).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::poolkey::LaunchSnapshot;
    use crate::store::{Store, LAUNCH_TTL_SECS};
    use alloy::primitives::Address;

    fn token() -> Address {
        "0x1234567890123456789012345678901234567890"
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
            tick_spacing: 60,
        }
    }

    fn non_zero_snapshot() -> LaunchSnapshot {
        LaunchSnapshot {
            token: token(),
            curve: "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                .parse()
                .unwrap(),
            pair_token: "0x1111111111111111111111111111111111111111"
                .parse()
                .unwrap(),
            pool_fee: 0,
            tick_spacing: 60,
        }
    }

    #[tokio::test]
    async fn upsert_eth_pair_get_hit() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::new();
        let cache = PrefetchCache::new(store, runtime);
        let snap = eth_snapshot();
        let now = 1_700_000_000;
        assert!(cache.upsert_launch(snap, now).await.unwrap());
        let got = cache.get_launch(snap.token).unwrap();
        assert_eq!(got.snap, snap);
        assert_eq!(got.launched_at, now);
    }

    #[tokio::test]
    async fn non_zero_pair_not_inserted() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::new();
        let cache = PrefetchCache::new(store.clone(), runtime);
        let snap = non_zero_snapshot();
        assert!(!cache.upsert_launch(snap, 1_700_000_000).await.unwrap());
        assert!(cache.get_launch(snap.token).is_none());
        assert!(store.get_launch(snap.token).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn mark_seeded_removes_from_hot_map() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::new();
        let cache = PrefetchCache::new(store.clone(), runtime);
        let snap = eth_snapshot();
        let now = 1_700_000_000;
        cache.upsert_launch(snap, now).await.unwrap();
        assert!(cache.get_launch(snap.token).is_some());
        cache.mark_seeded(snap.token, now + 1).await.unwrap();
        let got = cache.get_launch(snap.token).unwrap();
        assert_eq!(got.phase, crate::runtime::GradPhase::Seeded);
        let row = store.get_launch(snap.token).await.unwrap().unwrap();
        assert_eq!(row.seeded_at, Some(now + 1));
    }

    #[tokio::test]
    async fn boot_load_restores_unexpired_rows() {
        let store = Store::open_temp().await.unwrap();
        let now = 1_700_000_000;
        store
            .upsert_launch(&eth_snapshot(), now - 100)
            .await
            .unwrap();
        let runtime = RuntimeState::new();
        let cache = PrefetchCache::new(store, runtime);
        assert!(cache.get_launch(token()).is_none());
        cache.boot_load(now).await.unwrap();
        let got = cache.get_launch(token()).unwrap();
        assert_eq!(got.launched_at, now - 100);
    }

    #[tokio::test]
    async fn boot_load_drops_poison_0x60_row() {
        let store = Store::open_temp().await.unwrap();
        let now = 1_700_000_000;
        let poison = LaunchSnapshot {
            token: "0x0000000000000000000000000000000000000060"
                .parse()
                .unwrap(),
            curve: "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .unwrap(),
            pair_token: Address::ZERO,
            pool_fee: 0,
            tick_spacing: 200,
        };
        store.upsert_launch(&poison, now - 100).await.unwrap();
        store
            .upsert_launch(&eth_snapshot(), now - 100)
            .await
            .unwrap();
        let runtime = RuntimeState::new();
        let cache = PrefetchCache::new(store.clone(), runtime);
        cache.boot_load(now).await.unwrap();
        assert!(cache.get_launch(poison.token).is_none());
        assert!(cache.get_launch(token()).is_some());
        assert!(store.get_launch(poison.token).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn evict_expired_removes_stale_rows() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::new();
        let cache = PrefetchCache::new(store.clone(), runtime);
        let now = 1_700_000_000;
        let old = now - LAUNCH_TTL_SECS - 1;
        store.upsert_launch(&eth_snapshot(), old).await.unwrap();
        cache.boot_load(now).await.unwrap();
        assert_eq!(cache.evict_expired(now).await.unwrap(), 1);
        assert!(store.get_launch(token()).await.unwrap().is_none());
        assert!(cache.get_launch(token()).is_none());
    }

    #[tokio::test]
    async fn evict_expired_removes_from_ram_after_upsert() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::new();
        let cache = PrefetchCache::new(store.clone(), runtime);
        let snap = eth_snapshot();
        let now = 1_700_000_000;
        let old = now - LAUNCH_TTL_SECS - 1;
        cache.upsert_launch(snap, old).await.unwrap();
        assert!(cache.get_launch(snap.token).is_some());
        assert_eq!(cache.evict_expired(now).await.unwrap(), 1);
        assert!(cache.get_launch(snap.token).is_none());
        assert!(store.get_launch(snap.token).await.unwrap().is_none());
    }
}
