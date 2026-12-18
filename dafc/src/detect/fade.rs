use alloy::primitives::{Address, B256};
use std::collections::{HashMap, HashSet};

const SEEN_TX_TTL_SECS: i64 = 10 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FadeBurst {
    pub second: i64,
    pub sweepers: Vec<Address>,
    pub until_unix: i64,
}

pub struct FadeTracker {
    threshold: u32,
    cooldown_secs: u64,
    buckets: HashMap<i64, Vec<Address>>,
    active_bursts: Vec<FadeBurst>,
    seen_txs: HashMap<B256, i64>,
}

impl FadeTracker {
    pub fn new(threshold: u32, cooldown_secs: u64) -> Self {
        Self {
            threshold,
            cooldown_secs,
            buckets: HashMap::new(),
            active_bursts: Vec::new(),
            seen_txs: HashMap::new(),
        }
    }

    pub fn update_params(&mut self, threshold: u32, cooldown_secs: u64) {
        self.threshold = threshold;
        self.cooldown_secs = cooldown_secs;
    }

    pub fn observe_collect(
        &mut self,
        tx_hash: B256,
        from: Address,
        unix_second: i64,
    ) -> Option<FadeBurst> {
        self.active_bursts
            .retain(|burst| burst.until_unix >= unix_second);

        let seen_cutoff = unix_second - SEEN_TX_TTL_SECS;
        self.seen_txs.retain(|_, seen_at| *seen_at >= seen_cutoff);
        if self.seen_txs.contains_key(&tx_hash) {
            return None;
        }
        self.seen_txs.insert(tx_hash, unix_second);

        self.buckets.entry(unix_second).or_default().push(from);

        let cutoff = unix_second - 2;
        self.buckets.retain(|&sec, _| sec >= cutoff);

        let bucket = self.buckets.get(&unix_second)?;
        if bucket.len() < self.threshold as usize {
            return None;
        }

        let sweepers = unique_addresses(bucket);
        let burst = FadeBurst {
            second: unix_second,
            sweepers,
            until_unix: unix_second + self.cooldown_secs as i64,
        };
        self.active_bursts.push(burst.clone());
        Some(burst)
    }

    pub fn blocked(&self, hopper: Address, now_unix: i64) -> bool {
        self.active_bursts
            .iter()
            .any(|burst| now_unix <= burst.until_unix && burst.sweepers.contains(&hopper))
    }
}

fn unique_addresses(addrs: &[Address]) -> Vec<Address> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for addr in addrs {
        if seen.insert(*addr) {
            out.push(*addr);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_collects_do_not_fade() {
        let mut t = FadeTracker::new(5, 60);
        let mut burst = None;
        for i in 1..=4 {
            burst = t.observe_collect(
                B256::from([i; 32]),
                Address::from([i; 20]),
                1_700_000_000,
            );
        }
        assert!(burst.is_none());
    }

    #[test]
    fn fifth_collect_same_second_fades() {
        let mut t = FadeTracker::new(5, 60);
        let mut last = None;
        for i in 1..=5 {
            last = t.observe_collect(
                B256::from([i; 32]),
                Address::from([i; 20]),
                1_700_000_000,
            );
        }
        let b = last.expect("burst");
        assert_eq!(b.sweepers.len(), 5);
        assert_eq!(b.until_unix, 1_700_000_000 + 60);
        assert!(t.blocked(Address::from([1; 20]), 1_700_000_030));
        assert!(!t.blocked(Address::from([1; 20]), 1_700_000_061));
        assert!(!t.blocked(Address::from([9; 20]), 1_700_000_030));
    }

    #[test]
    fn earlier_burst_sweepers_stay_blocked_after_later_burst() {
        let mut t = FadeTracker::new(5, 60);

        for i in 1..=5 {
            t.observe_collect(B256::from([i; 32]), Address::from([i; 20]), 10);
        }
        let hopper_a = Address::from([1; 20]);
        assert!(t.blocked(hopper_a, 30));

        for i in 10..=14 {
            t.observe_collect(B256::from([i; 32]), Address::from([i; 20]), 20);
        }
        assert!(t.blocked(hopper_a, 30));

        let hopper_b = Address::from([10; 20]);
        assert!(t.blocked(hopper_b, 30));

        assert!(!t.blocked(hopper_a, 71));
        assert!(t.blocked(hopper_b, 71));
    }

    #[test]
    fn next_second_is_a_new_bucket() {
        let mut t = FadeTracker::new(5, 60);
        for i in 1..=4 {
            t.observe_collect(B256::from([i; 32]), Address::from([i; 20]), 10);
        }
        assert!(t
            .observe_collect(B256::from([5; 32]), Address::from([5; 20]), 11)
            .is_none());
    }

    #[test]
    fn duplicate_tx_hash_is_ignored() {
        let mut t = FadeTracker::new(1, 60);
        let tx_hash = B256::from([7; 32]);
        let from = Address::from([9; 20]);

        let first = t.observe_collect(tx_hash, from, 100).expect("first burst");
        let second = t.observe_collect(tx_hash, from, 101);

        assert_eq!(first.sweepers, vec![from]);
        assert!(second.is_none());
    }

    #[test]
    fn update_params_applies_live_without_clearing_existing_bursts() {
        let mut t = FadeTracker::new(5, 60);
        for i in 1..=5 {
            t.observe_collect(B256::from([i; 32]), Address::from([i; 20]), 10);
        }
        assert!(t.blocked(Address::from([1; 20]), 20));

        t.update_params(2, 30);
        assert!(t.blocked(Address::from([1; 20]), 20));
        assert!(t
            .observe_collect(B256::from([21; 32]), Address::from([21; 20]), 11)
            .is_none());
        let burst = t
            .observe_collect(B256::from([22; 32]), Address::from([22; 20]), 11)
            .expect("new burst");
        assert_eq!(burst.until_unix, 11 + 30);
    }
}
