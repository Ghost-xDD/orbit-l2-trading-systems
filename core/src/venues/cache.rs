//! Process-local warm cache for resolved routes, keyed by lowercase token
//! address. Same bounded-FIFO-eviction shape as `copytrade::watcher`'s
//! `TxDedup` — a plain `HashMap` would grow unbounded over a long-running
//! process; a real LRU crate isn't worth a new dependency for this.
//!
//! A cache hit means "no discovery RPC at all" for a token this process has
//! already resolved once — the acceptance criterion the plan calls out
//! explicitly ("a known-route cache hit adds no discovery RPCs").

use super::descriptor::RouteDescriptor;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

const CACHE_CAP: usize = 8192;

pub struct RouteCache {
    inner: Mutex<Inner>,
}

struct Inner {
    map: HashMap<String, RouteDescriptor>,
    order: VecDeque<String>,
}

impl Default for RouteCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RouteCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    pub fn get(&self, token: &str) -> Option<RouteDescriptor> {
        let inner = self.inner.lock().unwrap();
        inner.map.get(token).cloned()
    }

    pub fn put(&self, token: String, route: RouteDescriptor) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.map.contains_key(&token) {
            inner.order.push_back(token.clone());
            while inner.order.len() > CACHE_CAP {
                if let Some(oldest) = inner.order.pop_front() {
                    inner.map.remove(&oldest);
                }
            }
        }
        inner.map.insert(token, route);
    }

    /// Forget a cached route that has been proven wrong. `order` is left alone
    /// — a stale entry there only costs one no-op `map.remove` at eviction.
    pub fn invalidate(&self, token: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.map.remove(token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::descriptor::{ResolveSource, RouteConfidence};

    #[test]
    fn get_returns_none_until_put() {
        let cache = RouteCache::new();
        assert!(cache.get("0xabc").is_none());
        cache.put(
            "0xabc".into(),
            RouteDescriptor::v3(
                "0xpool".into(),
                true,
                10_000,
                ResolveSource::Receipt,
                RouteConfidence::Inferred,
            ),
        );
        assert!(cache.get("0xabc").is_some());
    }

    #[test]
    fn eviction_bounds_memory() {
        let cache = RouteCache::new();
        for i in 0..(CACHE_CAP + 10) {
            cache.put(
                format!("0x{i}"),
                RouteDescriptor::unknown(ResolveSource::Receipt),
            );
        }
        // First-inserted keys should have been evicted.
        assert!(cache.get("0x0").is_none());
        assert!(cache.get(&format!("0x{}", CACHE_CAP + 9)).is_some());
    }
}
