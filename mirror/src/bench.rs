use base64::Engine;

/// In-process p99 budget, derived from a ~100ms L2 block.
///
/// The original 10ms figure assumed 8 cores. This box has 2. 25ms is a quarter
/// of the block, leaving the rest for send plus Phase 1/2 decode and encode.
pub const GATE_P99_NS: u64 = 25_000_000; // 25ms

/// In-process p99 plus sequencer-send p99. 40% of the block kept as margin.
pub const GATE_PLUS_SEND_NS: u64 = 60_000_000; // 60ms

pub fn gate_ok(p99_ns: u64) -> bool {
    p99_ns <= GATE_P99_NS
}

pub fn plus_send_ok(process_p99_ns: u64, send_p99_ns: u64) -> bool {
    process_p99_ns.saturating_add(send_p99_ns) <= GATE_PLUS_SEND_NS
}

pub fn synthetic_envelope(raw_tx: &[u8], n: usize, sequence: u64, timestamp: u64) -> String {
    let mut item = Vec::with_capacity(1 + raw_tx.len());
    item.push(4u8);
    item.extend_from_slice(raw_tx);

    let mut batch = Vec::new();
    batch.push(3u8);
    for _ in 0..n {
        batch.extend_from_slice(&(item.len() as u64).to_be_bytes());
        batch.extend_from_slice(&item);
    }

    let b64 = base64::engine::general_purpose::STANDARD.encode(&batch);
    format!(
        r#"{{"version":1,"messages":[{{"sequenceNumber":{sequence},"message":{{"message":{{"header":{{"timestamp":{timestamp}}},"l2Msg":"{b64}"}}}}}}]}}"#
    )
}

pub fn percentile_ns(samples: &[u64], p: f64) -> u64 {
    assert!(!samples.is_empty(), "percentile of empty");

    let mut sorted = samples.to_vec();
    sorted.sort_unstable();

    let max_index = sorted.len() - 1;
    let idx = ((p / 100.0) * max_index as f64).round() as usize;
    sorted[idx.min(max_index)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::parse_feed_frame;

    #[test]
    fn synthetic_200_is_one_kind3_frame() {
        let raw = include_bytes!("../testdata/signed_tx.bin");
        let text = synthetic_envelope(raw, 200, 42, 99);
        let frames = parse_feed_frame(&text);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].sequence, 42);
        assert_eq!(frames[0].timestamp, 99);
        assert_eq!(frames[0].payloads.len(), 200);
    }

    #[test]
    fn percentile_sorts() {
        let s = [10u64, 20, 30, 40, 50];
        assert_eq!(percentile_ns(&s, 0.0), 10);
        assert_eq!(percentile_ns(&s, 100.0), 50);
        assert_eq!(percentile_ns(&s, 50.0), 30);
    }

    #[test]
    fn twenty_five_ms_in_process_gate() {
        assert!(gate_ok(24_999_999));
        assert!(gate_ok(25_000_000));
        assert!(!gate_ok(25_000_001));
    }

    #[test]
    fn sixty_ms_compute_plus_send_gate() {
        assert!(plus_send_ok(4_500_000, 39_600_000));
        assert!(plus_send_ok(25_000_000, 35_000_000));
        assert!(!plus_send_ok(25_000_000, 35_000_001));
        assert!(!plus_send_ok(22_400_000, 39_600_000));
    }
}
