pub mod abi;
pub mod error;
pub mod pool;
pub mod v3;
pub mod v4;

use alloy::primitives::B256;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Instant;
use tokio::sync::{Mutex, OwnedMutexGuard};

pub use error::{ExecAttempt, ExecError};
pub use pool::{SwapperStatus, WalletGuard, WalletPool, WalletSlot, WalletSlotStatus};
pub use v3::{buy_exact_eth, read_mark_price, resolve_pool, sell_exact_tokens, V3Route};

#[derive(Default)]
struct ExecSendLockInner {
    mutex: Arc<Mutex<()>>,
    busy: AtomicBool,
}

#[derive(Clone, Default)]
pub struct ExecSendLock(Arc<ExecSendLockInner>);

pub struct ExecLockGuard {
    _guard: OwnedMutexGuard<()>,
    inner: Arc<ExecSendLockInner>,
}

impl ExecSendLock {
    pub fn new() -> Self {
        Self(Arc::new(ExecSendLockInner::default()))
    }

    pub async fn lock_owned(&self) -> ExecLockGuard {
        let inner = Arc::clone(&self.0);
        let guard = inner.mutex.clone().lock_owned().await;
        inner.busy.store(true, Ordering::Release);
        ExecLockGuard {
            _guard: guard,
            inner,
        }
    }

    pub fn try_lock_owned(&self) -> Option<ExecLockGuard> {
        let inner = Arc::clone(&self.0);
        let guard = inner.mutex.clone().try_lock_owned().ok()?;
        inner.busy.store(true, Ordering::Release);
        Some(ExecLockGuard {
            _guard: guard,
            inner,
        })
    }

    pub fn is_busy(&self) -> bool {
        self.0.busy.load(Ordering::Acquire)
    }
}

impl Drop for ExecLockGuard {
    fn drop(&mut self) {
        self.inner.busy.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone)]
pub struct ExecLatency {
    pub send_started: Instant,
    pub send_returned: Instant,
    pub receipt_at: Instant,
}

pub struct ExecFill {
    pub tokens: f64,
    pub eth: f64,
    pub tx_hash: B256,
    pub price: f64,
    pub attempt: Option<ExecAttempt>,
    pub block_number: Option<u64>,
    pub latency: Option<ExecLatency>,
}
