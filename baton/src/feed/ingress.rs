use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedSource {
    Live,
    Recovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueKind {
    Priority,
    Normal,
}

#[derive(Debug, Clone)]
pub struct TxEnvelope {
    pub signature: String,
    pub slot: u64,
    pub source: FeedSource,
    pub received: Instant,
    pub filters: Vec<String>,
    pub json: Value,
}

pub const PRIORITY_CAP: usize = 256;
pub const NORMAL_CAP: usize = 256;

pub type EnqueueResult = Result<QueueKind, QueueKind>;

#[derive(Default)]
pub struct IngressStats {
    pub priority_depth: AtomicUsize,
    pub normal_depth: AtomicUsize,
    pub priority_drops: AtomicU64,
    pub normal_drops: AtomicU64,
}

#[derive(Clone)]
pub struct IngressQueues {
    priority: mpsc::Sender<TxEnvelope>,
    normal: mpsc::Sender<TxEnvelope>,
    pub stats: Arc<IngressStats>,
}

pub struct IngressWorker {
    priority: mpsc::Receiver<TxEnvelope>,
    normal: mpsc::Receiver<TxEnvelope>,
    stats: Arc<IngressStats>,
}

pub fn queue_for_filters(filters: &[String]) -> QueueKind {
    if filters.iter().any(|f| f == "packs") {
        QueueKind::Priority
    } else {
        QueueKind::Normal
    }
}

impl IngressQueues {
    pub fn new() -> (Self, IngressWorker) {
        Self::new_with_caps(PRIORITY_CAP, NORMAL_CAP)
    }

    pub fn new_with_caps(priority_cap: usize, normal_cap: usize) -> (Self, IngressWorker) {
        let (priority_tx, priority_rx) = mpsc::channel(priority_cap);
        let (normal_tx, normal_rx) = mpsc::channel(normal_cap);
        let stats = Arc::new(IngressStats::default());
        (
            Self {
                priority: priority_tx,
                normal: normal_tx,
                stats: Arc::clone(&stats),
            },
            IngressWorker {
                priority: priority_rx,
                normal: normal_rx,
                stats,
            },
        )
    }

    pub fn depths(&self) -> (usize, usize) {
        (
            self.stats.priority_depth.load(Ordering::Relaxed),
            self.stats.normal_depth.load(Ordering::Relaxed),
        )
    }

    pub fn try_enqueue(&self, env: TxEnvelope) -> EnqueueResult {
        let kind = queue_for_filters(&env.filters);
        let (tx, depth, drops) = match kind {
            QueueKind::Priority => (
                &self.priority,
                &self.stats.priority_depth,
                &self.stats.priority_drops,
            ),
            QueueKind::Normal => (
                &self.normal,
                &self.stats.normal_depth,
                &self.stats.normal_drops,
            ),
        };
        // Increment before send so a concurrent recv cannot underflow the
        // dashboard depth to usize::MAX. Roll back if the channel rejects.
        depth.fetch_add(1, Ordering::Relaxed);
        match tx.try_send(env) {
            Ok(()) => Ok(kind),
            Err(_) => {
                depth.fetch_sub(1, Ordering::Relaxed);
                drops.fetch_add(1, Ordering::Relaxed);
                Err(kind)
            }
        }
    }
}

impl IngressWorker {
    pub async fn recv(&mut self) -> Option<TxEnvelope> {
        let msg = tokio::select! {
            biased;
            msg = self.priority.recv() => msg,
            msg = self.normal.recv() => msg,
        };
        if let Some(ref env) = msg {
            match queue_for_filters(&env.filters) {
                QueueKind::Priority => {
                    self.stats.priority_depth.fetch_sub(1, Ordering::Relaxed);
                }
                QueueKind::Normal => {
                    self.stats.normal_depth.fetch_sub(1, Ordering::Relaxed);
                }
            }
        }
        msg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_filter_is_priority_dbc_is_normal() {
        assert_eq!(queue_for_filters(&["packs".into()]), QueueKind::Priority);
        assert_eq!(queue_for_filters(&["dbc".into()]), QueueKind::Normal);
        assert_eq!(
            queue_for_filters(&["dbc".into(), "packs".into()]),
            QueueKind::Priority,
            "any packs match wins"
        );
        assert_eq!(queue_for_filters(&[]), QueueKind::Normal);
    }

    #[tokio::test]
    async fn priority_is_drained_before_queued_dbc() {
        let (q, mut worker) = IngressQueues::new();
        let dbc = envelope("dbc-sig", 1, vec!["dbc".into()]);
        let pack = envelope("pack-sig", 1, vec!["packs".into()]);
        assert!(q.try_enqueue(dbc).is_ok());
        assert!(q.try_enqueue(pack).is_ok());
        let first = worker.recv().await.expect("first");
        assert_eq!(first.signature, "pack-sig");
        let second = worker.recv().await.expect("second");
        assert_eq!(second.signature, "dbc-sig");
    }

    #[tokio::test]
    async fn saturation_returns_fault_and_does_not_silently_drop() {
        let (q, _worker) = IngressQueues::new_with_caps(1, 1);
        let a = envelope("a", 1, vec!["packs".into()]);
        let b = envelope("b", 1, vec!["packs".into()]);
        assert_eq!(q.try_enqueue(a), Ok(QueueKind::Priority));
        assert_eq!(q.try_enqueue(b), Err(QueueKind::Priority));
    }

    #[tokio::test]
    async fn depth_rolls_back_on_saturation_and_decrements_after_recv() {
        let (q, mut worker) = IngressQueues::new_with_caps(1, 1);
        assert_eq!(q.depths(), (0, 0));

        assert_eq!(
            q.try_enqueue(envelope("p1", 1, vec!["packs".into()])),
            Ok(QueueKind::Priority)
        );
        assert_eq!(q.depths(), (1, 0));

        assert_eq!(
            q.try_enqueue(envelope("p2", 1, vec!["packs".into()])),
            Err(QueueKind::Priority)
        );
        assert_eq!(
            q.depths(),
            (1, 0),
            "failed send must roll back; depth must not wrap"
        );
        assert_eq!(q.stats.priority_drops.load(Ordering::Relaxed), 1);

        assert_eq!(
            q.try_enqueue(envelope("n1", 1, vec!["dbc".into()])),
            Ok(QueueKind::Normal)
        );
        assert_eq!(q.depths(), (1, 1));
        assert_eq!(
            q.try_enqueue(envelope("n2", 1, vec!["dbc".into()])),
            Err(QueueKind::Normal)
        );
        assert_eq!(q.depths(), (1, 1));
        assert_eq!(q.stats.normal_drops.load(Ordering::Relaxed), 1);

        let first = worker.recv().await.expect("priority");
        assert_eq!(first.signature, "p1");
        assert_eq!(q.depths(), (0, 1));
        let second = worker.recv().await.expect("normal");
        assert_eq!(second.signature, "n1");
        assert_eq!(q.depths(), (0, 0));
    }

    fn envelope(sig: &str, slot: u64, filters: Vec<String>) -> TxEnvelope {
        TxEnvelope {
            signature: sig.to_owned(),
            slot,
            source: FeedSource::Live,
            received: Instant::now(),
            filters,
            json: serde_json::json!({}),
        }
    }
}
