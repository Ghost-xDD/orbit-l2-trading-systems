use alloy::primitives::{Address, B256};
use std::collections::{HashMap, HashSet};

const BIND_TTL_SECS: i64 = 30 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpBurst {
    pub token: Address,
    pub second: i64,
    pub froms: Vec<Address>,
}

#[derive(Debug, Clone)]
struct ShooterBind {
    tokens: HashSet<Address>,
    until_unix: i64,
}

pub struct DumpTracker {
    threshold: u32,
    binds: HashMap<Address, ShooterBind>,
    buckets: HashMap<(i64, Address), HashSet<Address>>,
    seen_txs: HashSet<B256>,
    dumped: HashSet<(i64, Address)>,
}

impl DumpTracker {
    pub fn new(threshold: u32) -> Self {
        Self {
            threshold,
            binds: HashMap::new(),
            buckets: HashMap::new(),
            seen_txs: HashSet::new(),
            dumped: HashSet::new(),
        }
    }

    pub fn set_threshold(&mut self, threshold: u32) {
        if threshold > 0 {
            self.threshold = threshold;
        }
    }

    pub fn bind(&mut self, shooter: Address, token: Address, now_unix: i64) {
        let entry = self.binds.entry(shooter).or_insert(ShooterBind {
            tokens: HashSet::new(),
            until_unix: now_unix + BIND_TTL_SECS,
        });
        entry.tokens.insert(token);
        entry.until_unix = now_unix + BIND_TTL_SECS;
    }

    pub fn is_bound_shooter(&self, from: Address, now_unix: i64) -> bool {
        self.binds
            .get(&from)
            .is_some_and(|b| b.until_unix >= now_unix)
    }

    pub fn bound_tokens(&self, from: Address, now_unix: i64) -> HashSet<Address> {
        self.binds
            .get(&from)
            .filter(|b| b.until_unix >= now_unix)
            .map(|b| b.tokens.clone())
            .unwrap_or_default()
    }

    pub fn dumped_this_second(&self, token: Address, unix: i64) -> bool {
        self.dumped.contains(&(unix, token))
    }

    pub fn observe_ur(
        &mut self,
        tx_hash: B256,
        from: Address,
        _ur: Address,
        unix: i64,
        token: Address,
    ) -> Option<DumpBurst> {
        if self.seen_txs.contains(&tx_hash) {
            return None;
        }
        self.seen_txs.insert(tx_hash);
        if !self.is_bound_shooter(from, unix) {
            return None;
        }

        let bucket = self.buckets.entry((unix, token)).or_default();
        bucket.insert(from);
        if bucket.len() < self.threshold as usize {
            return None;
        }

        let mut froms: Vec<Address> = bucket.iter().copied().collect();
        froms.sort();
        self.dumped.insert((unix, token));
        Some(DumpBurst {
            token,
            second: unix,
            froms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ur_addr() -> Address {
        "0x8876789976dEcBfCbBbe364623C63652db8C0904"
            .parse()
            .unwrap()
    }

    fn hash(i: u8) -> B256 {
        B256::from([i; 32])
    }

    #[test]
    fn three_distinct_shooter_ur_same_second_dumps() {
        let mut d = DumpTracker::new(3);
        let token = Address::from([1; 20]);
        let ur = ur_addr();
        for i in 1..=3 {
            let from = Address::from([i; 20]);
            d.bind(from, token, 1_700_000_000);
            let burst = d.observe_ur(hash(i), from, ur, 1_700_000_000, token);
            if i < 3 {
                assert!(burst.is_none());
            } else {
                assert!(burst.is_some());
            }
        }
    }

    #[test]
    fn three_ur_from_same_shooter_do_not_dump() {
        let mut d = DumpTracker::new(3);
        let token = Address::from([1; 20]);
        let s = Address::from([9; 20]);
        d.bind(s, token, 0);
        for i in 1..=3 {
            assert!(d.observe_ur(hash(i), s, ur_addr(), 10, token).is_none());
        }
    }

    #[test]
    fn set_threshold_changes_dump_trigger() {
        let mut d = DumpTracker::new(3);
        d.set_threshold(2);
        let token = Address::from([1; 20]);
        let ur = ur_addr();
        for i in 1..=2 {
            let from = Address::from([i; 20]);
            d.bind(from, token, 1_700_000_000);
            let burst = d.observe_ur(hash(i), from, ur, 1_700_000_000, token);
            if i < 2 {
                assert!(burst.is_none());
            } else {
                assert!(burst.is_some());
            }
        }
    }
}
