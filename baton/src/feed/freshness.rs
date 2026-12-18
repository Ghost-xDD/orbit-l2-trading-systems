pub const MAX_ENTRY_LAG_SLOTS: u64 = 2;
pub const RECOVERY_REWIND_SLOTS: u64 = 32;

pub fn slot_lag(live_head: u64, tx_slot: u64) -> u64 {
    live_head.saturating_sub(tx_slot)
}

pub fn is_fresh(live_head: u64, tx_slot: u64) -> bool {
    slot_lag(live_head, tx_slot) <= MAX_ENTRY_LAG_SLOTS
}

pub fn advance_live_head(live_head: u64, observed: u64) -> u64 {
    live_head.max(observed)
}

pub fn recovery_from_slot(captured_live_head: u64, first_available: Option<u64>) -> u64 {
    let rewind = captured_live_head.saturating_sub(RECOVERY_REWIND_SLOTS);
    match first_available {
        Some(first) if rewind < first => first,
        _ => rewind,
    }
}

pub fn allow_entry_buy(fresh: bool) -> bool {
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lag_0_1_2_are_fresh_lag_3_is_not() {
        assert_eq!(slot_lag(100, 100), 0);
        assert!(is_fresh(100, 100));
        assert!(is_fresh(101, 100));
        assert!(is_fresh(102, 100));
        assert!(!is_fresh(103, 100));
        assert_eq!(slot_lag(103, 100), 3);
        assert!(allow_entry_buy(is_fresh(102, 100)));
        assert!(!allow_entry_buy(is_fresh(103, 100)));
    }

    #[test]
    fn tx_ahead_of_head_advances_head_then_is_fresh() {
        let head = advance_live_head(100, 105);
        assert_eq!(head, 105);
        assert!(is_fresh(head, 105));
        assert_eq!(advance_live_head(105, 104), 105);
    }

    #[test]
    fn recovery_window_clamps_to_32_and_first_available() {
        assert_eq!(
            recovery_from_slot(1_000, None),
            1_000 - RECOVERY_REWIND_SLOTS
        );
        assert_eq!(recovery_from_slot(1_000, Some(990)), 990);
        assert_eq!(recovery_from_slot(10, None), 0);
        assert_eq!(MAX_ENTRY_LAG_SLOTS, 2);
        assert_eq!(RECOVERY_REWIND_SLOTS, 32);
    }

    #[test]
    fn checkpoint_2000_behind_is_irrelevant_to_freshness() {
        // live head is independent of persisted checkpoint
        let live_head = 5_000;
        let persisted = 3_000;
        assert!(is_fresh(live_head, 4_999));
        assert_ne!(persisted, live_head);
    }
}
