use alloy::primitives::{Address, B256, U256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecAttempt {
    pub nonce: u64,
    pub token: Address,
    pub requested_tokens_wei: U256,
    pub token_balance_before_wei: U256,
    pub native_balance_before_wei: U256,
}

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

fn is_config_kill_or_unset(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("swapper_v4 is unset")
        || m.contains("runtime killed")
        || m.contains("invalid pool fee")
        || m.contains("invalid tick")
        || m.contains("poolkey must describe")
}

fn is_inclusion_or_revert_class(message: &str) -> bool {
    if is_config_kill_or_unset(message) {
        return false;
    }
    let m = message.to_ascii_lowercase();
    m.contains("broadcast rejected")
        || m.contains("revert")
        || m.contains("replacement")
        || m.contains("nonce too low")
        || m.contains("already known")
        || m.contains("underpriced")
        || m.contains("timed out")
        || m.contains("timeout")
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

    pub fn is_retryable(&self) -> bool {
        match self {
            Self::PreBroadcast(message) => is_inclusion_or_revert_class(message),
            Self::BlockedByStuckNonce { .. } | Self::PostBroadcast { .. } => false,
        }
    }

    pub fn is_nothing_to_sell(&self) -> bool {
        matches!(self, Self::PreBroadcast(message) if message.contains("nothing to sell"))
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_kill_and_unset_swapper_are_not_retryable() {
        for message in [
            "SWAPPER_V4 is unset",
            "runtime killed; refusing to send",
            "invalid pool fee: overflow",
            "invalid tick spacing: overflow",
            "PoolKey must describe a native/token pool, got currency0=0 currency1=0",
        ] {
            let err = ExecError::pre_broadcast(message);
            assert!(!err.is_retryable(), "{message}");
        }
    }

    #[test]
    fn inclusion_and_revert_class_are_retryable() {
        for message in [
            "broadcast rejected: nonce too low",
            "broadcast rejected: already known",
            "broadcast rejected: replacement transaction underpriced",
            "execution reverted",
            "broadcast rejected: timed out",
        ] {
            let err = ExecError::pre_broadcast(message);
            assert!(err.is_retryable(), "{message}");
        }
    }

    #[test]
    fn post_broadcast_is_not_retryable() {
        let err = ExecError::post_broadcast("receipt poll failed", None);
        assert!(!err.is_retryable());
    }
}
