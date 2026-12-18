use crate::detect::poolkey::LaunchSnapshot;
use crate::entry::DEFAULT_ENTRY_ETH;
use crate::entry::DEFAULT_GAS_GWEI;
use alloy::primitives::Address;
use arc_swap::ArcSwap;
use std::collections::HashMap;
use std::sync::Arc;

pub const SKIP_TAPE_CAP: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradPhase {
    Curve,
    Seeded,
    Bought,
    Skipped,
}

impl GradPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Curve => "curve",
            Self::Seeded => "seeded",
            Self::Bought => "bought",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedLaunch {
    pub snap: LaunchSnapshot,
    pub launched_at: i64,
    pub phase: GradPhase,
    pub cache_hit: bool,
}

#[derive(Debug, Clone)]
struct RuntimeSnapshot {
    feed_healthy: bool,
    armed: bool,
    killed: bool,
    size_eth: f64,
    gas_gwei: f64,
    last_detect_unix: Option<i64>,
    detect_to_submit_ms: Option<u64>,
    last_skip_reason: Option<String>,
    skip_tape: Vec<String>,
    launches: HashMap<Address, CachedLaunch>,
}

#[derive(Clone)]
pub struct RuntimeState {
    inner: Arc<ArcSwap<RuntimeSnapshot>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimePublicSnapshot {
    pub feed_healthy: bool,
    pub armed: bool,
    pub killed: bool,
    pub size_eth: f64,
    pub gas_gwei: f64,
    pub detect_to_submit_ms: Option<u64>,
    pub last_skip_reason: Option<String>,
    pub skip_tape: Vec<String>,
}

pub fn status_word(snapshot: &RuntimePublicSnapshot) -> &'static str {
    if snapshot.killed {
        "KILLED"
    } else if !snapshot.feed_healthy {
        "FEED DOWN"
    } else if snapshot.armed {
        "ARMED"
    } else {
        "DISARMED"
    }
}

impl RuntimeState {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ArcSwap::from_pointee(RuntimeSnapshot {
                feed_healthy: false,
                armed: false,
                killed: false,
                size_eth: DEFAULT_ENTRY_ETH,
                gas_gwei: DEFAULT_GAS_GWEI,
                last_detect_unix: None,
                detect_to_submit_ms: None,
                last_skip_reason: None,
                skip_tape: Vec::new(),
                launches: HashMap::new(),
            })),
        }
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

    pub fn set_armed(&self, armed: bool) {
        self.inner.rcu(|current| {
            if current.armed == armed {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.armed = armed;
            Arc::new(next)
        });
    }

    pub fn set_killed(&self, killed: bool) {
        self.inner.rcu(|current| {
            if current.killed == killed && (!killed || !current.armed) {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.killed = killed;
            if killed {
                next.armed = false;
            }
            Arc::new(next)
        });
    }

    pub fn set_size_eth(&self, size_eth: f64) {
        self.inner.rcu(|current| {
            if (current.size_eth - size_eth).abs() < f64::EPSILON {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.size_eth = size_eth;
            Arc::new(next)
        });
    }

    pub fn set_gas_gwei(&self, gas_gwei: f64) {
        if !gas_gwei.is_finite() || gas_gwei <= 0.0 {
            return;
        }
        self.inner.rcu(|current| {
            if (current.gas_gwei - gas_gwei).abs() < f64::EPSILON {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.gas_gwei = gas_gwei;
            Arc::new(next)
        });
    }

    pub fn record_detect(&self, unix: i64) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.last_detect_unix = Some(unix);
            Arc::new(next)
        });
    }

    pub fn record_submit(&self, unix: i64) {
        self.inner.rcu(|current| {
            let Some(detect) = current.last_detect_unix else {
                return Arc::clone(current);
            };
            if unix < detect {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.detect_to_submit_ms = Some(((unix - detect).max(0) as u64) * 1000);
            Arc::new(next)
        });
    }

    pub fn record_skip(&self, reason: &str) {
        let reason = reason.to_owned();
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.last_skip_reason = Some(reason.clone());
            next.skip_tape.insert(0, reason.clone());
            next.skip_tape.truncate(SKIP_TAPE_CAP);
            Arc::new(next)
        });
    }

    pub fn insert_launch(&self, snap: LaunchSnapshot, launched_at: i64) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            if let Some(existing) = next.launches.get_mut(&snap.token) {
                existing.snap = snap;
                existing.cache_hit = true;
                return Arc::new(next);
            }
            next.launches.insert(
                snap.token,
                CachedLaunch {
                    snap,
                    launched_at,
                    phase: GradPhase::Curve,
                    cache_hit: true,
                },
            );
            Arc::new(next)
        });
    }

    pub fn get_launch(&self, token: Address) -> Option<CachedLaunch> {
        self.inner.load().launches.get(&token).cloned()
    }

    pub fn list_launches(&self) -> Vec<CachedLaunch> {
        let mut launches: Vec<_> = self.inner.load().launches.values().cloned().collect();
        launches.sort_by_key(|launch| -launch.launched_at);
        launches
    }

    pub fn set_cache_hit(&self, token: Address, cache_hit: bool) {
        self.inner.rcu(|current| {
            let Some(existing) = current.launches.get(&token) else {
                return Arc::clone(current);
            };
            if existing.cache_hit == cache_hit {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            if let Some(launch) = next.launches.get_mut(&token) {
                launch.cache_hit = cache_hit;
            }
            Arc::new(next)
        });
    }

    pub fn set_launch_phase(&self, token: Address, phase: GradPhase) {
        self.inner.rcu(|current| {
            let Some(existing) = current.launches.get(&token) else {
                return Arc::clone(current);
            };
            if existing.phase == phase
                || existing.phase == GradPhase::Bought && phase != GradPhase::Bought
            {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            if let Some(launch) = next.launches.get_mut(&token) {
                if launch.phase != GradPhase::Bought || phase == GradPhase::Bought {
                    launch.phase = phase;
                }
            }
            Arc::new(next)
        });
    }

    pub fn remove_launch(&self, token: Address) {
        self.inner.rcu(|current| {
            if !current.launches.contains_key(&token) {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.launches.remove(&token);
            Arc::new(next)
        });
    }

    pub fn set_launches(&self, launches: HashMap<Address, CachedLaunch>) {
        self.inner.rcu(|current| {
            let mut next = (**current).clone();
            next.launches = launches.clone();
            Arc::new(next)
        });
    }

    pub fn launches_len(&self) -> usize {
        self.inner.load().launches.len()
    }

    pub fn evict_launches_before(&self, cutoff: i64) -> usize {
        let before = self.launches_len();
        self.inner.rcu(|current| {
            if !current
                .launches
                .values()
                .any(|launch| launch.launched_at <= cutoff)
            {
                return Arc::clone(current);
            }
            let mut next = (**current).clone();
            next.launches
                .retain(|_, launch| launch.launched_at > cutoff);
            Arc::new(next)
        });
        before - self.launches_len()
    }

    pub fn feed_healthy(&self) -> bool {
        self.inner.load().feed_healthy
    }

    pub fn snapshot(&self) -> RuntimePublicSnapshot {
        let current = self.inner.load();
        RuntimePublicSnapshot {
            feed_healthy: current.feed_healthy,
            armed: current.armed,
            killed: current.killed,
            size_eth: current.size_eth,
            gas_gwei: current.gas_gwei,
            detect_to_submit_ms: current.detect_to_submit_ms,
            last_skip_reason: current.last_skip_reason.clone(),
            skip_tape: current.skip_tape.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::DEFAULT_GAS_GWEI;

    #[test]
    fn boot_gas_is_default() {
        let runtime = RuntimeState::new();
        let snap = runtime.snapshot();
        assert!((snap.gas_gwei - DEFAULT_GAS_GWEI).abs() < 1e-12);
        assert_eq!(snap.detect_to_submit_ms, None);
        assert!(!snap.armed);
    }

    #[test]
    fn set_gas_round_trips() {
        let runtime = RuntimeState::new();
        runtime.set_gas_gwei(0.25);
        assert!((runtime.snapshot().gas_gwei - 0.25).abs() < 1e-12);
    }

    #[test]
    fn detect_then_submit_records_delta_ms() {
        let runtime = RuntimeState::new();
        runtime.record_detect(1_000);
        runtime.record_submit(1_002);
        assert_eq!(runtime.snapshot().detect_to_submit_ms, Some(2_000));
    }

    #[test]
    fn set_launches_does_not_reset_gas() {
        let runtime = RuntimeState::new();
        runtime.set_gas_gwei(0.3);
        runtime.set_launches(HashMap::new());
        assert!((runtime.snapshot().gas_gwei - 0.3).abs() < 1e-12);
    }

    #[test]
    fn insert_launch_keeps_first_launched_at() {
        let runtime = RuntimeState::new();
        let snap = crate::detect::poolkey::LaunchSnapshot {
            token: Address::from([1; 20]),
            curve: Address::from([2; 20]),
            pair_token: Address::ZERO,
            pool_fee: 0,
            tick_spacing: 200,
        };
        runtime.insert_launch(snap, 100);
        runtime.insert_launch(snap, 400);
        assert_eq!(runtime.get_launch(snap.token).unwrap().launched_at, 100);
    }
}
