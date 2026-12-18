//! Latest-wins intake. The reader never drops; the worker drains everything
//! waiting and decides what is live and what is backlog by sequence.
//!
//! Live frames get full recovery (census, venue observation). Backlog frames get
//! router-bound recovery only, a CPU budget. Both are decided the same way; no
//! frame is exit-only and nothing about lateness skips a buy. `contested_after`
//! marks rows whose token traded again in a later frame we hold, so the tape can
//! price what lateness cost.

use std::collections::HashSet;
use std::hash::Hash;
use std::sync::mpsc::Receiver;

/// Everything queued on `rx`. Blocks for the first message only; `None` when
/// the sender side is gone.
pub fn drain<T>(rx: &Receiver<T>) -> Option<Vec<T>> {
    let first = rx.recv().ok()?;
    let mut all = vec![first];
    while let Ok(m) = rx.try_recv() {
        all.push(m);
    }
    Some(all)
}

pub struct Split<'a, F> {
    /// Older frames. Exit-only, router-bound recovery.
    pub backlog: &'a [F],
    /// The newest `keep` frames, in sequence order. Full recovery.
    pub live: &'a [F],
}

/// `frames` must already be in ascending sequence order.
pub fn split_newest<F>(frames: &[F], keep: usize) -> Split<'_, F> {
    let cut = frames.len().saturating_sub(keep);
    Split {
        backlog: &frames[..cut],
        live: &frames[cut..],
    }
}

/// What lateness actually costs: someone else traded the token after the
/// leader did. `per_frame[i]` is the set of tokens with a venue trade in frame
/// `i` (ascending sequence). Returns, for each frame, the tokens traded in any
/// *later* frame of the batch. A leader buy in frame `i` on a token in
/// `result[i]` is taped `contested`; it still fires.
pub fn contested_after<T: Eq + Hash + Clone>(per_frame: &[HashSet<T>]) -> Vec<HashSet<T>> {
    let mut out: Vec<HashSet<T>> = vec![HashSet::new(); per_frame.len()];
    let mut acc: HashSet<T> = HashSet::new();
    for i in (0..per_frame.len()).rev() {
        out[i] = acc.clone();
        acc.extend(per_frame[i].iter().cloned());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_takes_the_whole_queue_in_one_pass() {
        let (tx, rx) = std::sync::mpsc::channel::<u64>();
        for n in 0..70 {
            tx.send(n).unwrap();
        }
        let got = drain(&rx).unwrap();
        assert_eq!(got.len(), 70);
        assert_eq!(got.first(), Some(&0));
        assert_eq!(got.last(), Some(&69));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn drain_returns_none_once_the_reader_hangs_up() {
        let (tx, rx) = std::sync::mpsc::channel::<u64>();
        tx.send(1).unwrap();
        drop(tx);
        assert_eq!(drain(&rx), Some(vec![1]));
        assert_eq!(drain(&rx), None);
    }

    #[test]
    fn seventy_frames_keep_the_newest_four() {
        let frames: Vec<u64> = (100..170).collect();
        let s = split_newest(&frames, 4);
        assert_eq!(s.backlog.len(), 66);
        assert_eq!(s.live, &[166, 167, 168, 169]);
        assert_eq!(s.backlog.first(), Some(&100));
        assert_eq!(s.backlog.last(), Some(&165));
    }

    #[test]
    fn a_normal_block_is_all_live() {
        let frames = [200u64];
        let s = split_newest(&frames, 4);
        assert!(s.backlog.is_empty());
        assert_eq!(s.live, &[200]);
    }

    #[test]
    fn contested_is_tokens_traded_in_later_frames_only() {
        let per_frame: Vec<HashSet<&str>> = vec![
            HashSet::from(["A"]),
            HashSet::new(),
            HashSet::from(["B", "A"]),
            HashSet::from(["C"]),
        ];
        let c = contested_after(&per_frame);
        assert_eq!(c[0], HashSet::from(["A", "B", "C"]));
        assert_eq!(c[1], HashSet::from(["A", "B", "C"]));
        assert_eq!(c[2], HashSet::from(["C"]));
        assert!(c[3].is_empty(), "the newest frame is never contested");
    }

    #[test]
    fn a_burst_with_no_repeat_tokens_contests_nothing_relevant() {
        let per_frame: Vec<HashSet<&str>> = vec![
            HashSet::from(["X"]),
            HashSet::from(["Y"]),
            HashSet::from(["Z"]),
        ];
        let c = contested_after(&per_frame);
        assert!(!c[0].contains("X"), "X only traded in frame 0 itself");
        assert!(c[0].contains("Y") && c[0].contains("Z"));
        assert_eq!(contested_after::<&str>(&[]), Vec::<HashSet<&str>>::new());
    }

    #[test]
    fn keep_zero_is_all_backlog() {
        let frames = [1u64, 2, 3];
        let s = split_newest(&frames, 0);
        assert_eq!(s.backlog, &[1, 2, 3]);
        assert!(s.live.is_empty());
    }
}
