use crate::detect::never_arm::is_never_arm;
use crate::types::HopperSource;
use alloy::primitives::Address;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HopperEntry {
    pub address: Address,
    pub source: HopperSource,
    pub last_seen_unix: i64,
    pub enabled: bool,
}

#[derive(Debug, Default, Clone)]
pub struct HotSet {
    entries: HashMap<Address, HopperEntry>,
}

impl HotSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert(&mut self, addr: Address, source: HopperSource, now_unix: i64) {
        if is_never_arm(addr) {
            return;
        }
        let entry = self.entries.entry(addr).or_insert(HopperEntry {
            address: addr,
            source,
            last_seen_unix: now_unix,
            enabled: true,
        });
        if entry.source == HopperSource::Manual && source != HopperSource::Manual {
            // keep Manual
        } else {
            entry.source = source;
        }
        entry.last_seen_unix = now_unix;
        entry.enabled = true;
    }

    pub fn force_drop(&mut self, addr: Address) {
        self.entries.remove(&addr);
    }

    pub fn set_enabled(&mut self, addr: Address, enabled: bool) {
        if let Some(entry) = self.entries.get_mut(&addr) {
            entry.enabled = enabled;
        }
    }

    pub fn is_hot(&self, addr: Address, now_unix: i64, ttl_secs: u64) -> bool {
        let Some(entry) = self.entries.get(&addr) else {
            return false;
        };
        if !entry.enabled {
            return false;
        }
        now_unix - entry.last_seen_unix <= ttl_secs as i64
    }

    pub fn watch_from(&self, now_unix: i64, ttl_secs: u64) -> HashSet<Address> {
        self.entries
            .iter()
            .filter(|(&addr, _)| self.is_hot(addr, now_unix, ttl_secs))
            .map(|(&addr, _)| addr)
            .collect()
    }

    pub fn get(&self, addr: Address) -> Option<&HopperEntry> {
        self.entries.get(&addr)
    }

    pub fn iter(&self) -> impl Iterator<Item = &HopperEntry> {
        self.entries.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DAFC_NEVER_ARM;

    const TTL_12H: u64 = 12 * 3600;

    #[test]
    fn native_arm_is_hot_within_12h() {
        let mut s = HotSet::new();
        let a = Address::from([9; 20]);
        s.upsert(a, HopperSource::Native, 1_000);
        assert!(s.is_hot(a, 1_000, TTL_12H));
        assert!(s.is_hot(a, 1_000 + TTL_12H as i64, TTL_12H));
        assert!(!s.is_hot(a, 1_000 + TTL_12H as i64 + 1, TTL_12H));
    }

    #[test]
    fn f664_style_9h30_still_hot_at_12h_ttl() {
        let mut s = HotSet::new();
        let a = Address::from([0xf6; 20]);
        s.upsert(a, HopperSource::Native, 0);
        let nine_five = (9.5 * 3600.0) as i64;
        assert!(s.is_hot(a, nine_five, TTL_12H));
        assert!(!s.is_hot(a, TTL_12H as i64 + 1, TTL_12H));
    }

    #[test]
    fn never_arm_is_not_inserted() {
        let mut s = HotSet::new();
        s.upsert(DAFC_NEVER_ARM, HopperSource::Native, 0);
        assert!(s.watch_from(0, TTL_12H).is_empty());
    }

    #[test]
    fn force_drop_removes() {
        let mut s = HotSet::new();
        let a = Address::from([7; 20]);
        s.upsert(a, HopperSource::Manual, 0);
        s.force_drop(a);
        assert!(!s.is_hot(a, 0, TTL_12H));
    }

    #[test]
    fn upsert_refreshes_last_seen() {
        let mut s = HotSet::new();
        let a = Address::from([6; 20]);
        s.upsert(a, HopperSource::Native, 0);
        s.upsert(a, HopperSource::Native, 10);
        assert!(s.is_hot(a, 10 + TTL_12H as i64, TTL_12H));
    }

    #[test]
    fn manual_source_is_sticky() {
        let mut s = HotSet::new();
        let a = Address::from([5; 20]);
        s.upsert(a, HopperSource::Manual, 0);
        s.upsert(a, HopperSource::Native, 10);
        assert_eq!(s.get(a).unwrap().source, HopperSource::Manual);
        assert_eq!(s.get(a).unwrap().last_seen_unix, 10);
    }
}
