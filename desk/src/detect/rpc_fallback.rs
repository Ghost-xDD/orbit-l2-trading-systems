use std::time::Duration;

pub const FEED_UNHEALTHY_GRACE: Duration = Duration::from_secs(5);

pub fn rpc_fallback_should_crawl(
    feed_healthy: bool,
    unhealthy_for: Duration,
    ever_healthy: bool,
) -> bool {
    ever_healthy && !feed_healthy && unhealthy_for >= FEED_UNHEALTHY_GRACE
}

pub fn rpc_fallback_resume_cursor(latest: u64, backfill: u64) -> u64 {
    latest.saturating_sub(backfill)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_does_not_crawl_until_a_healthy_feed_drops() {
        assert!(!rpc_fallback_should_crawl(
            false,
            Duration::from_secs(60),
            false
        ));
        assert!(!rpc_fallback_should_crawl(true, Duration::ZERO, true));
        assert!(!rpc_fallback_should_crawl(
            false,
            Duration::from_secs(4),
            true
        ));
        assert!(rpc_fallback_should_crawl(
            false,
            Duration::from_secs(5),
            true
        ));
    }

    #[test]
    fn fallback_resume_cursor_uses_desk_backfill_of_three() {
        assert_eq!(rpc_fallback_resume_cursor(100, 3), 97);
        assert_eq!(rpc_fallback_resume_cursor(1, 3), 0);
    }
}
