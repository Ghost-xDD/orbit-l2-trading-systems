use crate::config::Config;
use super::v4::{broadcast_signed, ensure_not_killed, recover_ambiguous_nonce, wait_receipt};
use crate::exec::{ExecError, ExecSendLock};
use crate::gas::fees_from_gwei;
use crate::nonce::NonceManager;
use crate::runtime::RuntimeState;
use crate::wallet::HotWallet;
use alloy::network::TransactionBuilder;
use alloy::primitives::{Address, B256, U256};
use alloy::rpc::types::TransactionRequest;
use tokio::sync::OwnedMutexGuard;

/// Fixed gas units for a native ETH transfer.
const NATIVE_TRANSFER_GAS_LIMIT: u128 = 21_000;

pub async fn transfer_native_eth(
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    held: Option<OwnedMutexGuard<()>>,
    runtime: &RuntimeState,
    to: Address,
    amount_wei: U256,
    gas_gwei: f64,
) -> Result<B256, ExecError> {
    let _guard = match held {
        Some(held) => held,
        None => send_lock.lock_owned().await,
    };
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    recover_ambiguous_nonce(&provider, wallet, nonce).await?;
    ensure_not_killed(runtime)?;
    let reserved = nonce.reserve()?;
    let fees = fees_from_gwei(gas_gwei);
    let req = TransactionRequest::default()
        .with_to(to)
        .with_value(amount_wei)
        .with_from(wallet.address)
        .with_nonce(reserved)
        .with_gas_limit(NATIVE_TRANSFER_GAS_LIMIT)
        .with_max_fee_per_gas(fees.max_fee_per_gas)
        .with_max_priority_fee_per_gas(fees.max_priority_fee_per_gas);
    let broadcast = match broadcast_signed(cfg, req, wallet, &provider).await {
        Ok(broadcast) => broadcast,
        Err(error) => {
            if matches!(error, ExecError::PreBroadcast(_)) {
                nonce.rollback();
            } else {
                let tx_hash = match &error {
                    ExecError::PostBroadcast { tx_hash, .. }
                    | ExecError::BlockedByStuckNonce { tx_hash, .. } => *tx_hash,
                    ExecError::PreBroadcast(_) => None,
                };
                if let Some(tx_hash) = tx_hash {
                    nonce.mark_stuck(reserved, Some(tx_hash), false);
                }
            }
            return Err(error);
        }
    };
    let receipt = wait_receipt(&provider, broadcast.tx_hash, broadcast.receipt)
        .await
        .map_err(|error| {
            nonce.mark_stuck(reserved, Some(broadcast.tx_hash), false);
            ExecError::post_broadcast(format!("transfer receipt: {error}"), Some(broadcast.tx_hash))
        })?;
    if !receipt.status() {
        return Err(ExecError::post_broadcast(
            "native transfer reverted",
            Some(receipt.transaction_hash),
        ));
    }
    Ok(receipt.transaction_hash)
}

#[cfg(test)]
mod tests {
    #[test]
    fn transfer_is_21k_exec_first_and_rolls_back_retryable() {
        let src = include_str!("transfer.rs");
        let prod = src.split("#[cfg(test)]").next().expect("transfer production");
        assert!(prod.contains("NATIVE_TRANSFER_GAS_LIMIT: u128 = 21_000"));
        assert!(prod.contains("nonce.rollback()"));
        assert!(prod.contains("Some(held)"));
        assert!(prod.contains("exec_provider"));
        assert!(prod.contains("broadcast_signed"));
        assert!(prod.contains("ensure_not_killed"));
        assert!(
            prod.contains("matches!(error, ExecError::PreBroadcast(_))"),
            "pre-broadcast abort must rollback reserved nonce"
        );
        assert!(
            !prod.contains("error.is_retryable()"),
            "must not gate rollback on is_retryable()"
        );
        assert!(
            !prod.contains("tracing::info!(url") && !prod.contains("rpc_url"),
            "must not log RPC URLs"
        );
    }
}
