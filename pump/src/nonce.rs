//! Atomic nonce allocator seeded from chain pending count.

use crate::exec::ExecError;
use crate::wallet::HotWallet;
use alloy::primitives::B256;
use alloy::providers::Provider;
use anyhow::Result;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StuckNonce {
    pub nonce: u64,
    pub tx_hash: Option<B256>,
    pub exit_reconciliation: bool,
}

/// Tracks the next nonce to hand out. `rollback` undoes the most recent
/// `reserve` when a send is aborted before broadcast.
pub struct NonceManager {
    next: AtomicU64,
    stuck: Mutex<Option<StuckNonce>>,
}

impl NonceManager {
    pub async fn seed(wallet: &HotWallet) -> Result<Self> {
        let provider = wallet.exec_provider()?;
        tracing::debug!(role = "exec", method = "eth_getTransactionCount", "rpc");
        let n = provider
            .get_transaction_count(wallet.address)
            .pending()
            .await?;
        Ok(Self::seed_at(n))
    }

    /// Construct with a known starting nonce (unit tests / no RPC).
    pub fn seed_at(n: u64) -> Self {
        Self {
            next: AtomicU64::new(n),
            stuck: Mutex::new(None),
        }
    }

    /// Reserve the next nonce for one send attempt.
    pub fn reserve(&self) -> Result<u64, ExecError> {
        if let Some(stuck) = self.stuck() {
            return Err(ExecError::blocked_by_stuck_nonce(
                format!(
                    "nonce_stuck at {}; reconcile before another strategy send",
                    stuck.nonce
                ),
                stuck.tx_hash,
            ));
        }
        Ok(self.next.fetch_add(1, Ordering::SeqCst))
    }

    /// Undo the most recent `reserve` when nothing was broadcast.
    pub fn rollback(&self) {
        self.next.fetch_sub(1, Ordering::SeqCst);
    }

    /// Next nonce that would be issued (for tests / diagnostics).
    pub fn peek_next(&self) -> u64 {
        self.next.load(Ordering::SeqCst)
    }

    pub fn mark_stuck(&self, nonce: u64, tx_hash: Option<B256>, exit_reconciliation: bool) {
        *self.stuck.lock().expect("nonce stuck lock poisoned") = Some(StuckNonce {
            nonce,
            tx_hash,
            exit_reconciliation,
        });
    }

    pub fn stuck(&self) -> Option<StuckNonce> {
        *self.stuck.lock().expect("nonce stuck lock poisoned")
    }

    /// Chain state proved the ambiguous nonce was accepted/consumed.
    pub fn recover_at(&self, chain_pending: u64) {
        self.next.fetch_max(chain_pending, Ordering::SeqCst);
        *self.stuck.lock().expect("nonce stuck lock poisoned") = None;
    }

    /// RPC proved a known-hash ambiguous transaction is absent. Reuse its nonce
    /// for an explicit replacement rather than allocating above a hole.
    pub fn replace_stuck(&self) {
        let mut stuck = self.stuck.lock().expect("nonce stuck lock poisoned");
        if let Some(stuck_nonce) = *stuck {
            self.next.store(stuck_nonce.nonce, Ordering::SeqCst);
            *stuck = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_increments_and_rollback_reverses() {
        let mgr = NonceManager::seed_at(7);
        assert_eq!(mgr.reserve().unwrap(), 7);
        assert_eq!(mgr.reserve().unwrap(), 8);
        mgr.rollback();
        assert_eq!(mgr.reserve().unwrap(), 8);
    }

    #[test]
    fn seed_at_starts_at_chain_nonce() {
        let mgr = NonceManager::seed_at(42);
        assert_eq!(mgr.peek_next(), 42);
        assert_eq!(mgr.reserve().unwrap(), 42);
        assert_eq!(mgr.peek_next(), 43);
    }

    #[test]
    fn ambiguous_nonce_freezes_reservations_until_recovered() {
        let mgr = NonceManager::seed_at(7);
        assert_eq!(mgr.reserve().unwrap(), 7);
        mgr.mark_stuck(7, Some(alloy::primitives::B256::from([1; 32])), false);

        let error = mgr.reserve().unwrap_err();
        assert!(!error.is_retryable());
        assert!(error.to_string().contains("nonce_stuck"));
        assert_eq!(mgr.stuck().unwrap().nonce, 7);

        mgr.recover_at(8);
        assert!(mgr.stuck().is_none());
        assert_eq!(mgr.reserve().unwrap(), 8);
    }

    #[test]
    fn absent_ambiguous_transaction_can_reuse_reserved_nonce() {
        let mgr = NonceManager::seed_at(12);
        assert_eq!(mgr.reserve().unwrap(), 12);
        mgr.mark_stuck(12, Some(alloy::primitives::B256::from([2; 32])), false);

        mgr.replace_stuck();

        assert!(mgr.stuck().is_none());
        assert_eq!(mgr.reserve().unwrap(), 12);
    }
}
