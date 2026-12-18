use alloy::primitives::Address;
use alloy::signers::local::PrivateKeySigner;
use std::collections::HashSet;
use std::time::{Duration, Instant};

pub struct HotPathOut {
    pub elapsed: Duration,
    pub recovered: usize,
    pub roster_hits: usize,
    pub signed: Vec<u8>,
}

/// What to do with a message that just came off the queue.
#[derive(Debug, PartialEq, Eq)]
pub enum Triage {
    /// A live block. Recover every payload.
    Process,
    /// A backlog replay. Only its newest frame can still be actionable.
    NewestFrameOnly,
    /// Already later than a copy could land. Recovering it burns the cores
    /// that the next live block needs.
    SkipStale,
}

/// Decide whether a message is still worth the ECDSA cost.
///
/// The relay replays its history on connect, and one replay message can carry
/// hundreds of blocks. Recovering all of them takes hundreds of milliseconds,
/// during which live blocks sit in the queue and go stale themselves. Both
/// limits are disabled by passing zero, which restores the unfiltered
/// behaviour for before/after measurement.
pub fn triage(frame_count: usize, age: Duration, max_frames: usize, max_age: Duration) -> Triage {
    if !max_age.is_zero() && age > max_age {
        return Triage::SkipStale;
    }
    if max_frames > 0 && frame_count > max_frames {
        return Triage::NewestFrameOnly;
    }
    Triage::Process
}

/// How many of the newest frames in a drained batch get full recovery.
/// Zero when even the newest arrived too long ago for ECDSA to be worth it
/// (the worker itself stalled); the rest of the batch is backlog either way.
pub fn keep_newest(total: usize, age: Duration, max_frames: usize, max_age: Duration) -> usize {
    if !max_age.is_zero() && age > max_age {
        return 0;
    }
    if max_frames == 0 {
        return total;
    }
    total.min(max_frames)
}

/// Lateness clocks. Measured on every decided row, never a gate: block count is
/// inflated by bursts (six blocks in one second), wall time by second
/// granularity, clock skew and post-stall backdated headers. Neither can tell a
/// harmless late copy from a harmful one; `contested` on the row and the fill's
/// own `min_out` are what do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChainLag {
    /// `now − frame.timestamp` in seconds. `None` when the frame has no timestamp.
    pub wall_secs: Option<i64>,
    /// `chain_head − frame.sequence`. `None` when no head has been cached yet.
    /// Informational: bursts make this large while the frame is sub-second old.
    pub head_blocks: Option<i64>,
}

pub fn chain_lag(
    frame_timestamp: u64,
    now_unix_secs: u64,
    sequence: u64,
    chain_head: u64,
) -> ChainLag {
    ChainLag {
        wall_secs: (frame_timestamp > 0).then(|| now_unix_secs as i64 - frame_timestamp as i64),
        head_blocks: (chain_head > 0).then(|| chain_head as i64 - sequence as i64),
    }
}

/// Blocks the chain has sealed that are in no frame we hold:
/// `chain_head − newest_sequence_in_batch`. Bursts do not inflate this (their
/// frames are in the batch); a relay stall does. Negative when the feed is
/// ahead of the 100ms head poller. `None` without a head.
pub fn unseen_blocks(chain_head: u64, newest_seq: u64) -> Option<i64> {
    (chain_head > 0).then(|| chain_head as i64 - newest_seq as i64)
}

pub fn process_payloads(
    payloads: &[Vec<u8>],
    roster: &HashSet<Address>,
    signer: &PrivateKeySigner,
    nonce: u64,
) -> HotPathOut {
    let t0 = Instant::now();
    let txs = crate::recover::recover_parallel(payloads);
    let recovered = txs.len();
    let mut roster_hits = 0usize;
    let mut hit_to: Option<Address> = None;
    for tx in txs {
        if roster.contains(&tx.from) {
            roster_hits += 1;
            hit_to = tx.to;
        }
    }
    let to = hit_to.unwrap_or(signer.address());
    let signed = crate::sign::sign_dummy(signer, nonce, to, 21_000);
    HotPathOut {
        elapsed: t0.elapsed(),
        recovered,
        roster_hits,
        signed,
    }
}

pub fn process_frame(
    text: &str,
    roster: &HashSet<Address>,
    signer: &PrivateKeySigner,
    nonce: u64,
) -> HotPathOut {
    let t0 = Instant::now();
    let frames = crate::feed::parse_feed_frame(text);
    let mut payloads: Vec<Vec<u8>> = Vec::new();
    for frame in frames {
        payloads.extend(frame.payloads);
    }
    let mut out = process_payloads(&payloads, roster, signer, nonce);
    out.elapsed = t0.elapsed();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::synthetic_envelope;
    use crate::feed::parse_feed_frame;
    use alloy::primitives::address;

    const ANVIL_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    const GOLDEN: Address = address!("668698b46a4bcd1c7396646c7bd628a6ed864f8d");

    #[test]
    fn miss_path_still_emits_signed_bytes() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let text = include_str!("../testdata/envelope_signed_tx.json");
        let roster = HashSet::from([Address::repeat_byte(0xab)]);
        let out = process_frame(text, &roster, &signer, 0);
        assert_eq!(out.recovered, 1);
        assert_eq!(out.roster_hits, 0);
        assert!(!out.signed.is_empty());
        assert!(out.elapsed > Duration::ZERO);
    }

    #[test]
    fn hit_path_counts_the_golden_sender() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let text = include_str!("../testdata/envelope_signed_tx.json");
        let roster = HashSet::from([GOLDEN]);
        let out = process_frame(text, &roster, &signer, 1);
        assert_eq!(out.roster_hits, 1);
        assert!(!out.signed.is_empty());
    }

    #[test]
    fn two_hundred_tx_frame_recovers_two_hundred() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let raw = include_bytes!("../testdata/signed_tx.bin");
        let text = synthetic_envelope(raw, 200, 9_999, 1);
        assert_eq!(parse_feed_frame(&text)[0].payloads.len(), 200);
        let roster = HashSet::from([GOLDEN]);
        let out = process_frame(&text, &roster, &signer, 0);
        assert_eq!(out.recovered, 200);
        assert_eq!(out.roster_hits, 200);
        assert!(!out.signed.is_empty());
    }

    const BLOCK: Duration = Duration::from_millis(100);

    #[test]
    fn a_fresh_single_frame_block_is_processed_whole() {
        assert_eq!(
            triage(1, Duration::from_millis(2), 4, BLOCK),
            Triage::Process
        );
    }

    #[test]
    fn a_replay_message_keeps_only_its_newest_frame() {
        assert_eq!(
            triage(240, Duration::from_millis(2), 4, BLOCK),
            Triage::NewestFrameOnly
        );
    }

    #[test]
    fn a_message_later_than_one_block_is_skipped() {
        assert_eq!(
            triage(1, Duration::from_millis(101), 4, BLOCK),
            Triage::SkipStale
        );
    }

    #[test]
    fn staleness_wins_over_replay_so_backlog_is_never_recovered_late() {
        assert_eq!(
            triage(240, Duration::from_millis(850), 4, BLOCK),
            Triage::SkipStale
        );
    }

    #[test]
    fn zeroed_limits_restore_unfiltered_behaviour() {
        assert_eq!(
            triage(240, Duration::from_secs(9), 0, Duration::ZERO),
            Triage::Process
        );
    }

    #[test]
    fn exactly_at_the_limits_is_not_yet_stale_or_replay() {
        assert_eq!(triage(4, BLOCK, 4, BLOCK), Triage::Process);
    }

    #[test]
    fn keep_newest_bounds_full_recovery_to_max_frames() {
        assert_eq!(keep_newest(1, Duration::from_millis(2), 4, BLOCK), 1);
        assert_eq!(keep_newest(3, Duration::from_millis(2), 4, BLOCK), 3);
        assert_eq!(keep_newest(70, Duration::from_millis(2), 4, BLOCK), 4);
        assert_eq!(keep_newest(70, Duration::from_millis(2), 0, BLOCK), 70);
    }

    #[test]
    fn keep_newest_is_zero_when_the_worker_itself_stalled() {
        assert_eq!(keep_newest(1, Duration::from_millis(101), 4, BLOCK), 0);
        assert_eq!(keep_newest(70, Duration::from_millis(850), 4, BLOCK), 0);
        assert_eq!(
            keep_newest(70, Duration::from_secs(9), 4, Duration::ZERO),
            4
        );
        assert_eq!(keep_newest(4, BLOCK, 4, BLOCK), 4);
    }

    #[test]
    fn chain_lag_reports_both_clocks_or_none() {
        let lag = chain_lag(1_000, 1_030, 500, 596);
        assert_eq!(lag.wall_secs, Some(30));
        assert_eq!(lag.head_blocks, Some(96));
        assert_eq!(chain_lag(0, 1_000, 500, 0), ChainLag::default());
        assert_eq!(chain_lag(1_000, 1_001, 500, 498).head_blocks, Some(-2));
    }

    #[test]
    fn unseen_blocks_is_the_relay_stall_not_the_burst() {
        // 0x6701a9: the relay held the frame 24s; the chain sealed 246 blocks we never saw.
        assert_eq!(unseen_blocks(1_246, 1_000), Some(246));
        // Six blocks sealed in one second, all six frames in the batch: nothing unseen.
        assert_eq!(unseen_blocks(1_006, 1_006), Some(0));
        // Feed ahead of the 100ms head poller.
        assert_eq!(unseen_blocks(998, 1_000), Some(-2));
        assert_eq!(unseen_blocks(0, 1_000), None);
    }

    #[test]
    fn hot_path_has_no_lateness_gate() {
        let src = include_str!("hot_path.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        for word in ["feed_behind", "feed_off", "FEED_BEHIND", "FEED_OFF"] {
            assert!(
                !body.contains(word),
                "{word}: lateness is measured, not gated"
            );
        }
    }

    #[test]
    fn hot_modules_have_no_io_needles() {
        for (name, src) in [
            ("feed.rs", include_str!("feed.rs")),
            ("recover.rs", include_str!("recover.rs")),
            ("sign.rs", include_str!("sign.rs")),
            ("hot_path.rs", include_str!("hot_path.rs")),
        ] {
            for needle in [
                concat!("to", "kio"),
                concat!("req", "west"),
                concat!("Pro", "vider"),
                concat!("Tcp", "Stream"),
                concat!("std", "::", "fs"),
            ] {
                assert!(
                    !src.contains(needle),
                    "{name} contains forbidden needle {needle}"
                );
            }
        }
    }
}
