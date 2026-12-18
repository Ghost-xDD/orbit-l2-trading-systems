use alloy::primitives::{Address, B256, U256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecAttempt {
    pub nonce: u64,
    pub token: Address,
    pub requested_tokens_wei: U256,
    pub token_balance_before_wei: U256,
    pub native_balance_before_wei: U256,
    pub weth_balance_before_wei: U256,
}

/// Router executor failure. Callers may retry **once** only when [`ExecError::is_retryable`]
/// returns `true` (pre-broadcast failures). After `send()` succeeds, or when a tx hash
/// is known or broadcast may have happened, errors are **not** retryable — a retry could
/// duplicate the trade.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExecError {
    #[error("pre-broadcast: {0}")]
    PreBroadcast(String),
    #[error("blocked by stuck nonce: {message}{}", format_tx_suffix(tx_hash))]
    BlockedByStuckNonce {
        message: String,
        tx_hash: Option<B256>,
    },
    #[error("post-broadcast: {message}{}", format_tx_suffix(tx_hash))]
    PostBroadcast {
        message: String,
        tx_hash: Option<B256>,
        attempt: Option<Box<ExecAttempt>>,
    },
}

fn format_tx_suffix(tx_hash: &Option<B256>) -> String {
    tx_hash
        .map(|hash| format!(" (tx={hash})"))
        .unwrap_or_default()
}

impl ExecError {
    pub fn pre_broadcast(message: impl Into<String>) -> Self {
        Self::PreBroadcast(message.into())
    }

    pub fn post_broadcast(message: impl Into<String>, tx_hash: Option<B256>) -> Self {
        Self::PostBroadcast {
            message: message.into(),
            tx_hash,
            attempt: None,
        }
    }

    pub fn blocked_by_stuck_nonce(message: impl Into<String>, tx_hash: Option<B256>) -> Self {
        Self::BlockedByStuckNonce {
            message: message.into(),
            tx_hash,
        }
    }

    /// `true` only for failures that occurred before a broadcast attempt completed.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::PreBroadcast(_))
    }

    pub fn is_nothing_to_sell(&self) -> bool {
        matches!(self, Self::PreBroadcast(message) if message.contains("nothing to sell"))
    }

    pub fn is_own_attempt(&self) -> bool {
        matches!(
            self,
            Self::PostBroadcast {
                attempt: Some(_),
                ..
            }
        )
    }

    pub fn tx_hash(&self) -> Option<B256> {
        match self {
            Self::PostBroadcast { tx_hash, .. } | Self::BlockedByStuckNonce { tx_hash, .. } => {
                *tx_hash
            }
            Self::PreBroadcast(_) => None,
        }
    }

    pub fn with_attempt(mut self, attempt: ExecAttempt) -> Self {
        if let Self::PostBroadcast {
            attempt: stored, ..
        } = &mut self
        {
            *stored = Some(Box::new(attempt));
        }
        self
    }

    pub fn with_attempt_if_some(self, attempt: Option<ExecAttempt>) -> Self {
        match attempt {
            Some(attempt) => self.with_attempt(attempt),
            None => self,
        }
    }

    pub fn attempt(&self) -> Option<&ExecAttempt> {
        match self {
            Self::PostBroadcast { attempt, .. } => attempt.as_deref(),
            Self::PreBroadcast(_) | Self::BlockedByStuckNonce { .. } => None,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::PreBroadcast(message)
            | Self::BlockedByStuckNonce { message, .. }
            | Self::PostBroadcast { message, .. } => message,
        }
    }

    pub fn matches_revert_selector(&self, selector: [u8; 4]) -> bool {
        let needle = format!("0x{}", hex::encode(selector));
        self.message().to_ascii_lowercase().contains(&needle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_broadcast_is_retryable() {
        let err = ExecError::pre_broadcast("runtime killed");
        assert!(err.is_retryable());
        assert_eq!(err.tx_hash(), None);
        assert!(!err.is_nothing_to_sell());
    }

    #[test]
    fn nothing_to_sell_is_not_an_owned_attempt() {
        let err = ExecError::pre_broadcast("nothing to sell: token balance is zero");
        assert!(err.is_nothing_to_sell());
        assert!(!err.is_own_attempt());
        assert_eq!(err.tx_hash(), None);
    }

    #[test]
    fn post_broadcast_without_hash_is_not_retryable() {
        let err = ExecError::post_broadcast("send failed", None);
        assert!(!err.is_retryable());
        assert_eq!(err.tx_hash(), None);
    }

    #[test]
    fn post_broadcast_with_hash_is_not_retryable() {
        let hash = B256::ZERO;
        let err = ExecError::post_broadcast("receipt poll failed", Some(hash));
        assert!(!err.is_retryable());
        assert_eq!(err.tx_hash(), Some(hash));
    }

    #[test]
    fn blocked_by_stuck_nonce_is_not_an_owned_attempt() {
        let hash = B256::from([7; 32]);
        let err = ExecError::blocked_by_stuck_nonce("another exit is reconciling", Some(hash));

        assert!(!err.is_retryable());
        assert!(!err.is_own_attempt());
        assert_eq!(err.tx_hash(), Some(hash));
    }

    #[test]
    fn revert_selector_matcher_checks_error_message() {
        let err = ExecError::pre_broadcast("call reverted: data=0xdeadbeefcafebabe");
        assert!(err.matches_revert_selector([0xde, 0xad, 0xbe, 0xef]));
        assert!(!err.matches_revert_selector([0xca, 0xfe, 0xba, 0xbe]));
    }
}
