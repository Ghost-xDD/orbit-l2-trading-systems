use alloy::primitives::{Address, B256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DEFAULT_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug)]
pub struct AttemptDedup {
    ttl: Duration,
    entries: Mutex<HashMap<(Address, Address), AttemptState>>,
}

#[derive(Debug, Clone, Copy)]
struct AttemptState {
    touched_at: Instant,
    completed: bool,
}

impl AttemptDedup {
    pub fn new() -> Self {
        Self::with_ttl(DEFAULT_TTL)
    }

    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn try_claim(&self, token: Address, sender: Address) -> bool {
        let mut entries = self.entries.lock().unwrap();
        prune_expired(&mut entries, self.ttl);
        match entries.get(&(token, sender)) {
            Some(_) => false,
            None => {
                entries.insert(
                    (token, sender),
                    AttemptState {
                        touched_at: Instant::now(),
                        completed: false,
                    },
                );
                true
            }
        }
    }

    pub fn complete(&self, token: Address, sender: Address) {
        let mut entries = self.entries.lock().unwrap();
        entries.insert(
            (token, sender),
            AttemptState {
                touched_at: Instant::now(),
                completed: true,
            },
        );
    }

    pub fn abort(&self, token: Address, sender: Address) {
        let mut entries = self.entries.lock().unwrap();
        entries.remove(&(token, sender));
    }
}

const TRACE_TTL: Duration = Duration::from_secs(2 * 60);

#[derive(Debug, Clone)]
pub struct TraceDedup {
    ttl: Duration,
    entries: Arc<Mutex<HashMap<B256, AttemptState>>>,
}

impl TraceDedup {
    pub fn new() -> Self {
        Self::with_ttl(TRACE_TTL)
    }

    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn try_claim(&self, hash: B256) -> bool {
        let mut entries = self.entries.lock().unwrap();
        prune_trace_expired(&mut entries, self.ttl);
        match entries.get(&hash) {
            Some(_) => false,
            None => {
                entries.insert(
                    hash,
                    AttemptState {
                        touched_at: Instant::now(),
                        completed: false,
                    },
                );
                true
            }
        }
    }

    pub fn complete(&self, hash: B256) {
        let mut entries = self.entries.lock().unwrap();
        entries.insert(
            hash,
            AttemptState {
                touched_at: Instant::now(),
                completed: true,
            },
        );
    }

    pub fn abort(&self, hash: B256) {
        let mut entries = self.entries.lock().unwrap();
        entries.remove(&hash);
    }
}

fn prune_trace_expired(entries: &mut HashMap<B256, AttemptState>, ttl: Duration) {
    let now = Instant::now();
    entries.retain(|_, state| now.duration_since(state.touched_at) < ttl);
}

fn prune_expired(entries: &mut HashMap<(Address, Address), AttemptState>, ttl: Duration) {
    let now = Instant::now();
    entries.retain(|_, state| {
        let _completed = state.completed;
        now.duration_since(state.touched_at) < ttl
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    #[test]
    fn complete_blocks_retries_until_ttl_expires() {
        let dedup = AttemptDedup::with_ttl(Duration::from_millis(5));
        let token = addr(1);
        let sender = addr(2);

        assert!(dedup.try_claim(token, sender));
        dedup.complete(token, sender);
        assert!(!dedup.try_claim(token, sender));

        std::thread::sleep(Duration::from_millis(10));
        assert!(dedup.try_claim(token, sender));
    }

    #[test]
    fn abort_releases_claim_immediately() {
        let dedup = AttemptDedup::new();
        let token = addr(3);
        let sender = addr(4);

        assert!(dedup.try_claim(token, sender));
        dedup.abort(token, sender);
        assert!(dedup.try_claim(token, sender));
    }

    #[test]
    fn trace_dedup_blocks_second_claim_until_abort() {
        let dedup = TraceDedup::new();
        let hash = B256::from([7; 32]);
        assert!(dedup.try_claim(hash));
        assert!(!dedup.try_claim(hash));
        dedup.abort(hash);
        assert!(dedup.try_claim(hash));
    }

    #[test]
    fn trace_dedup_complete_blocks_until_ttl() {
        let dedup = TraceDedup::with_ttl(Duration::from_millis(5));
        let hash = B256::from([8; 32]);
        assert!(dedup.try_claim(hash));
        dedup.complete(hash);
        assert!(!dedup.try_claim(hash));
        std::thread::sleep(Duration::from_millis(10));
        assert!(dedup.try_claim(hash));
    }
}
