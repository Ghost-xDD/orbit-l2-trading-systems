use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256};

use crate::types::{Position, VenueId};

#[derive(Debug, Clone)]
pub struct TimerJob {
    pub deadline: Instant,
    pub wallet_index: usize,
    pub entry_hash: Option<B256>,
    pub venue: Option<VenueId>,
    pub token: Address,
    pub leader: Address,
}

#[derive(Debug, Default)]
pub struct TimerHeap {
    q: BinaryHeap<Reverse<(Instant, Address, Address)>>,
    jobs: HashMap<(Address, Address), TimerJob>,
}

impl TimerHeap {
    pub fn push(&mut self, job: TimerJob) {
        self.q.push(Reverse((job.deadline, job.leader, job.token)));
        self.jobs.insert((job.leader, job.token), job);
    }

    pub fn contains(&self, leader: Address, token: Address) -> bool {
        self.jobs.contains_key(&(leader, token))
    }

    pub fn jobs(&self) -> impl Iterator<Item = &TimerJob> {
        self.jobs.values()
    }
}

impl TimerHeap {
    pub fn peek_deadline(&self) -> Option<Instant> {
        self.q.peek().map(|Reverse((d, _, _))| *d)
    }

    pub fn pop_due(&mut self, now: Instant) -> Vec<TimerJob> {
        let mut out = Vec::new();
        while let Some(Reverse((dl, leader, token))) = self.q.peek().copied() {
            if dl > now {
                break;
            }
            self.q.pop();
            let Some(job) = self.jobs.remove(&(leader, token)) else {
                continue;
            };
            if job.deadline > now {
                self.q.push(Reverse((job.deadline, leader, token)));
                self.jobs.insert((leader, token), job);
                continue;
            }
            out.push(job);
        }
        out
    }

    pub fn drain_stale<F>(&mut self, mut stale: F) -> Vec<TimerJob>
    where
        F: FnMut(&TimerJob) -> bool,
    {
        let keys: Vec<(Address, Address)> = self
            .jobs
            .iter()
            .filter(|(_, job)| stale(job))
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|k| self.jobs.remove(&k))
            .collect()
    }
}

/// Anchor on feed sighting of our hash. Fallback: broadcast instant + one 100ms block.
pub fn deadline(
    seen_at: Option<Instant>,
    broadcast_at: Option<Instant>,
    hold_secs: u64,
    now: Instant,
) -> Instant {
    let start = seen_at.unwrap_or_else(|| {
        broadcast_at
            .map(|t| t + Duration::from_millis(100))
            .unwrap_or(now)
    });
    start + Duration::from_secs(hold_secs)
}

pub fn deadline_of(pos: &Position, now: Instant) -> Instant {
    deadline(pos.seen_at, pos.broadcast_at, pos.hold_secs, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ExitMode, Route, VenueId, USDG};
    use alloy::primitives::{Address, U256};

    fn job(deadline: Instant, wallet_index: usize, token: u8) -> TimerJob {
        TimerJob {
            deadline,
            wallet_index,
            entry_hash: None,
            venue: Some(VenueId::E492),
            token: Address::repeat_byte(token),
            leader: Address::repeat_byte(0xaa),
        }
    }

    #[test]
    fn heap_two_jobs_same_wallet_index_both_schedule() {
        let now = Instant::now();
        let mut heap = TimerHeap::default();
        let leader = Address::repeat_byte(0xaa);
        heap.push(job(now + Duration::from_secs(10), 0, 0x11));
        heap.push(job(now + Duration::from_secs(1), 0, 0x22));
        assert!(heap.contains(leader, Address::repeat_byte(0x11)));
        assert!(heap.contains(leader, Address::repeat_byte(0x22)));
        assert_eq!(heap.jobs().count(), 2);
        let due = heap.pop_due(now + Duration::from_secs(2));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].token, Address::repeat_byte(0x22));
        assert!(heap.contains(leader, Address::repeat_byte(0x11)));
        assert!(!heap.contains(leader, Address::repeat_byte(0x22)));
    }

    #[test]
    fn heap_push_same_pair_replaces() {
        let now = Instant::now();
        let mut heap = TimerHeap::default();
        let leader = Address::repeat_byte(0xaa);
        let token = Address::repeat_byte(0x11);
        heap.push(job(now + Duration::from_secs(10), 0, 0x11));
        heap.push(job(now + Duration::from_secs(1), 0, 0x11));
        assert_eq!(heap.jobs().count(), 1);
        assert!(heap.contains(leader, token));
        assert!(heap.pop_due(now).is_empty());
        let due = heap.pop_due(now + Duration::from_secs(2));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].deadline, now + Duration::from_secs(1));
    }

    #[test]
    fn deadline_prefers_seen_at() {
        let now = Instant::now();
        let seen = now + Duration::from_secs(1);
        let broadcast = now;
        assert_eq!(
            deadline(Some(seen), Some(broadcast), 5, now),
            seen + Duration::from_secs(5)
        );
    }

    #[test]
    fn deadline_falls_back_to_broadcast_plus_one_block() {
        let now = Instant::now();
        let broadcast = now;
        assert_eq!(
            deadline(None, Some(broadcast), 5, now),
            broadcast + Duration::from_millis(100) + Duration::from_secs(5)
        );
    }

    #[test]
    fn heap_pops_due_in_deadline_order_without_sleep() {
        let now = Instant::now();
        let mut heap = TimerHeap::default();
        heap.push(job(now + Duration::from_secs(10), 1, 0x11));
        heap.push(job(now + Duration::from_secs(1), 0, 0x22));
        assert!(heap.pop_due(now).is_empty());
        let due = heap.pop_due(now + Duration::from_secs(2));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].token, Address::repeat_byte(0x22));
        assert!(heap.contains(Address::repeat_byte(0xaa), Address::repeat_byte(0x11)));
        assert!(!heap.contains(Address::repeat_byte(0xaa), Address::repeat_byte(0x22)));
    }

    #[test]
    fn drain_stale_removes_matching_jobs_and_leaves_others() {
        let now = Instant::now();
        let mut heap = TimerHeap::default();
        heap.push(job(now + Duration::from_secs(10), 1, 0x11));
        heap.push(job(now + Duration::from_secs(20), 2, 0x22));
        let dropped = heap.drain_stale(|j| j.token == Address::repeat_byte(0x11));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].token, Address::repeat_byte(0x11));
        assert!(!heap.contains(Address::repeat_byte(0xaa), Address::repeat_byte(0x11)));
        assert!(heap.contains(Address::repeat_byte(0xaa), Address::repeat_byte(0x22)));
        assert!(heap.pop_due(now).is_empty());
        let due = heap.pop_due(now + Duration::from_secs(21));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].token, Address::repeat_byte(0x22));
    }

    #[test]
    fn timer_source_has_no_park() {
        let src = include_str!("timer.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        assert!(!prod.contains("fn resign"));
        assert!(!prod.contains("cap_below_base"));
        assert!(!prod.contains("claim_index"));
        assert!(!prod.contains("sell_hash"));
        assert!(!prod.contains("pub raw:"));
    }

    #[test]
    fn deadline_of_uses_position_clocks() {
        let now = Instant::now();
        let pos = Position {
            token: Address::repeat_byte(0x11),
            amount: U256::from(1),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: Some(now),
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        assert_eq!(
            deadline_of(&pos, now),
            now + Duration::from_millis(100) + Duration::from_secs(24)
        );
    }
}
