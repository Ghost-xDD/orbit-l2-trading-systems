use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CLIENT_PING_EVERY: Duration = Duration::from_secs(10);
pub const UNARY_SLOT_EVERY: Duration = Duration::from_secs(2);
pub const STREAM_STALL: Duration = Duration::from_secs(15);
pub const LAG_REPLACE_SLOTS: u64 = 8;
pub const LAG_REPLACE_STREAK: u32 = 2;
pub const BACKOFF_MIN: Duration = Duration::from_millis(100);
pub const BACKOFF_MAX: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedStatus {
    Live,
    Degraded,
}

impl Default for FeedStatus {
    fn default() -> Self {
        Self::Degraded
    }
}

#[derive(Debug, Clone)]
pub struct FeedHealth {
    pub status: FeedStatus,
    pub live_head_slot: Option<u64>,
    pub endpoint_head_slot: Option<u64>,
    pub lag_slots: Option<u64>,
    pub last_activity: Option<Instant>,
    pub last_activity_unix: Option<i64>,
    pub last_target_signature: Option<String>,
    pub last_target_slot: Option<u64>,
    pub reconnects: u64,
    pub recovery_active: bool,
    pub recovery_from: Option<u64>,
    pub recovery_to: Option<u64>,
    pub recovery_current: Option<u64>,
    pub priority_depth: usize,
    pub normal_depth: usize,
    pub priority_drops: u64,
    pub normal_drops: u64,
}

impl Default for FeedHealth {
    fn default() -> Self {
        Self {
            status: FeedStatus::Degraded,
            live_head_slot: None,
            endpoint_head_slot: None,
            lag_slots: None,
            last_activity: None,
            last_activity_unix: None,
            last_target_signature: None,
            last_target_slot: None,
            reconnects: 0,
            recovery_active: false,
            recovery_from: None,
            recovery_to: None,
            recovery_current: None,
            priority_depth: 0,
            normal_depth: 0,
            priority_drops: 0,
            normal_drops: 0,
        }
    }
}

pub fn slot_lag_vs_endpoint(live_head: u64, endpoint_head: u64) -> u64 {
    endpoint_head.saturating_sub(live_head)
}

pub fn unix_secs_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn note_activity(last: Instant, now: Instant) -> Instant {
    let _ = last;
    now
}

pub fn stall_after(last_activity: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_activity) >= STREAM_STALL
}

pub fn lag_streak_after(prev_streak: u32, lag: u64) -> u32 {
    if lag > LAG_REPLACE_SLOTS {
        prev_streak.saturating_add(1)
    } else {
        0
    }
}

pub fn should_replace_for_lag(streak: u32) -> bool {
    streak >= LAG_REPLACE_STREAK
}

pub fn next_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(BACKOFF_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_or_tx_activity_prevents_15s_stall() {
        let t0 = Instant::now();
        assert!(!stall_after(t0, t0 + Duration::from_secs(14)));
        assert!(stall_after(t0, t0 + Duration::from_secs(15)));
        let after_ping = note_activity(t0, t0 + Duration::from_secs(14));
        assert!(!stall_after(after_ping, t0 + Duration::from_secs(15)));
    }

    #[test]
    fn two_consecutive_lag_checks_above_8_replace() {
        let mut streak = 0;
        streak = lag_streak_after(streak, 9);
        assert!(!should_replace_for_lag(streak));
        streak = lag_streak_after(streak, 9);
        assert!(should_replace_for_lag(streak));
        streak = lag_streak_after(streak, 3);
        assert_eq!(streak, 0);
    }

    #[test]
    fn backoff_starts_at_100ms_and_caps_at_5s() {
        let mut b = BACKOFF_MIN;
        assert_eq!(b, Duration::from_millis(100));
        b = next_backoff(b);
        assert_eq!(b, Duration::from_millis(200));
        for _ in 0..10 {
            b = next_backoff(b);
        }
        assert_eq!(b, BACKOFF_MAX);
    }
}
